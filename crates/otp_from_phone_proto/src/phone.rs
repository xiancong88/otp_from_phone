//! Phone side (GATT server / Noise responder), sans-IO.
//!
//! The host (Android) feeds in packets written to `REQ`, sends `Output::send` as notifications on
//! `RSP`, and reacts to events. For `get_code` the engine does *not* answer by itself: it raises
//! [`PhoneEvent::ApprovalRequested`] and waits for the host to call [`PhoneEngine::approve`] (after
//! the biometric) or [`PhoneEngine::deny`].

use crate::frag::{fragment, packet_size_for_mtu, Reassembler, DEFAULT_PACKET_SIZE};
use crate::link::{Error, Link, OpenError, Output};
use crate::msg::{ErrorCode, Message, PROTO_VERSION};
use crate::noise::{wipe, Handshake, Keypair, PublicKey};
use crate::pairing::MAX_FAILED_ATTEMPTS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhoneEvent {
    /// Handshake done with a known helper.
    SessionOpened { helper: PublicKey },
    /// Valid IK handshake from a key that is not in the paired list. No reply was sent.
    UnknownHelperRejected { helper: PublicKey },
    Hello { app: String },
    /// Show the approval UI for this origin; then call `approve` or `deny` with the same `id`.
    /// `icon`: the site's icon (PNG) if the browser sent one; display only.
    ApprovalRequested { id: u64, origin: String, username: Option<String>, icon: Option<Vec<u8>> },
    /// Helper asked to unpair. Delete its key. The link has been reset.
    Unpaired { helper: PublicKey },
    /// Garbage or failed authentication. The link has been reset; the host should disconnect.
    ChannelError(String),
    /// Pairing handshake succeeded. Persist this helper key. The PSK is already wiped and pairing
    /// mode is over; the session carries on as a normal one (`SessionOpened` follows).
    Paired { helper: PublicKey },
    /// A pairing handshake failed authentication (wrong PSK). Pairing mode is still open if
    /// `remaining > 0`. The host should drop the connection (a `ChannelError` accompanies this).
    PairingAttemptFailed { remaining: u8 },
    /// Pairing mode ended without success (too many failed attempts).
    PairingClosed { reason: String },
}

enum State {
    Idle,
    /// Pairing: sent message 2, waiting for the helper's message 3 (which proves the PSK).
    PairingMsg3(Handshake),
    Ready(Link),
}

struct PairingMode {
    psk: [u8; 32],
    failures: u8,
}

pub struct PhoneEngine {
    keys: Keypair,
    paired: Vec<PublicKey>,
    app: String,
    packet_size: usize,
    rx: Reassembler,
    state: State,
    pending: Option<u64>,
    pairing: Option<PairingMode>,
}

impl PhoneEngine {
    pub fn new(keys: Keypair, paired_helpers: Vec<PublicKey>, app_version: &str) -> Self {
        Self {
            keys,
            paired: paired_helpers,
            app: app_version.to_string(),
            packet_size: DEFAULT_PACKET_SIZE,
            rx: Reassembler::new(),
            state: State::Idle,
            pending: None,
            pairing: None,
        }
    }

    // ---- pairing mode (PROTOCOL.md section 5) ---------------------------------------------

    /// The user scanned the QR and confirmed: accept exactly one `XXpsk3` handshake with this PSK.
    /// Drops any current session. While open, `IK` reconnects are not served. The host must call
    /// [`PhoneEngine::cancel_pairing`] after 120 s.
    pub fn begin_pairing(&mut self, psk: [u8; 32]) {
        self.reset();
        if let Some(mut old) = self.pairing.take() {
            wipe(&mut old.psk);
        }
        self.pairing = Some(PairingMode { psk, failures: 0 });
    }

    /// Expiry, user cancel, or lock-out. Wipes the PSK.
    pub fn cancel_pairing(&mut self) {
        if let Some(mut p) = self.pairing.take() {
            wipe(&mut p.psk);
        }
        if matches!(self.state, State::PairingMsg3(_)) {
            self.state = State::Idle;
        }
    }

    pub fn is_pairing(&self) -> bool {
        self.pairing.is_some()
    }

    /// Call with the negotiated ATT MTU (`onMtuChanged`).
    pub fn set_mtu(&mut self, att_mtu: usize) {
        self.packet_size = packet_size_for_mtu(att_mtu);
    }

    pub fn set_paired_helpers(&mut self, keys: Vec<PublicKey>) {
        self.paired = keys;
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready(_))
    }

    /// Link dropped: forget the session, any partial message and any pending request.
    pub fn reset(&mut self) {
        // Pairing mode (and its failure count) deliberately survives a dropped connection.
        self.state = State::Idle;
        self.rx.reset();
        self.pending = None;
    }

    /// Feed one packet written by the helper to `REQ`.
    pub fn on_packet(&mut self, packet: &[u8]) -> Output<PhoneEvent> {
        let mut out = Output::default();
        let wire = match self.rx.push(packet) {
            Ok(Some(w)) => w,
            Ok(None) => return out,
            Err(e) => {
                out.events.push(PhoneEvent::ChannelError(format!("framing: {e}")));
                return out;
            }
        };
        match self.state {
            State::Idle if self.pairing.is_some() => self.handle_pairing_msg1(&wire, &mut out),
            State::Idle => self.handle_handshake(&wire, &mut out),
            State::PairingMsg3(_) => self.handle_pairing_msg3(&wire, &mut out),
            State::Ready(_) => self.handle_transport(&wire, &mut out),
        }
        out
    }

    fn handle_pairing_msg1(&mut self, wire: &[u8], out: &mut Output<PhoneEvent>) {
        let psk = match &self.pairing {
            Some(p) => p.psk,
            None => return,
        };
        let mut hs = match Handshake::xxpsk3_responder(&self.keys, &psk) {
            Ok(h) => h,
            Err(e) => return self.fail(out, format!("pairing setup: {e}")),
        };
        // XX message 1 is just the ephemeral key. Anything riding along (e.g. a 96-byte `IK`
        // message from an already-paired helper) is not a pairing attempt. It is not counted as a
        // failed attempt either: only message 3 proves PSK knowledge, so junk cannot burn the budget.
        match hs.read_message(wire) {
            Ok(payload) if payload.is_empty() => {}
            _ => return self.fail(out, "not a pairing handshake".into()),
        }
        let reply = match hs.write_message(&[]) {
            Ok(r) => r,
            Err(e) => return self.fail(out, format!("pairing reply: {e}")),
        };
        match fragment(&reply, self.packet_size) {
            Ok(p) => out.send.extend(p),
            Err(e) => return self.fail(out, format!("pairing reply: {e}")),
        }
        self.state = State::PairingMsg3(hs);
    }

    fn handle_pairing_msg3(&mut self, wire: &[u8], out: &mut Output<PhoneEvent>) {
        let mut hs = match std::mem::replace(&mut self.state, State::Idle) {
            State::PairingMsg3(h) => h,
            other => {
                self.state = other;
                return;
            }
        };
        let ok = matches!(hs.read_message(wire), Ok(p) if p.is_empty()) && hs.is_finished();
        let helper = hs.remote_static();
        match (ok, helper) {
            (true, Some(helper)) => match hs.into_transport() {
                Ok(t) => {
                    if !self.paired.contains(&helper) {
                        self.paired.push(helper);
                    }
                    self.cancel_pairing(); // single use: wipes the PSK
                    self.rx.reset();
                    self.state = State::Ready(Link::new(t));
                    out.events.push(PhoneEvent::Paired { helper });
                    out.events.push(PhoneEvent::SessionOpened { helper });
                }
                Err(e) => self.pairing_attempt_failed(out, format!("pairing: {e}")),
            },
            _ => self.pairing_attempt_failed(out, "pairing handshake failed authentication".into()),
        }
    }

    fn pairing_attempt_failed(&mut self, out: &mut Output<PhoneEvent>, why: String) {
        self.rx.reset();
        self.state = State::Idle;
        out.events.push(PhoneEvent::ChannelError(why));
        let remaining = match &mut self.pairing {
            Some(p) => {
                p.failures += 1;
                MAX_FAILED_ATTEMPTS.saturating_sub(p.failures)
            }
            None => 0,
        };
        out.events.push(PhoneEvent::PairingAttemptFailed { remaining });
        if remaining == 0 {
            self.cancel_pairing();
            out.events.push(PhoneEvent::PairingClosed { reason: "too many failed attempts".into() });
        }
    }

    fn handle_handshake(&mut self, wire: &[u8], out: &mut Output<PhoneEvent>) {
        let mut hs = match Handshake::ik_responder(&self.keys) {
            Ok(h) => h,
            Err(e) => return self.fail(out, format!("handshake setup: {e}")),
        };
        if hs.read_message(wire).is_err() {
            // Wrong prologue/version, wrong phone key, or garbage: nothing to say to them.
            return self.fail(out, "handshake message 1 rejected".into());
        }
        let helper = match hs.remote_static() {
            Some(k) => k,
            None => return self.fail(out, "handshake without static key".into()),
        };
        if !self.paired.contains(&helper) {
            out.events.push(PhoneEvent::UnknownHelperRejected { helper });
            return; // silent: no response at all
        }
        let reply = match hs.write_message(&[]) {
            Ok(r) => r,
            Err(e) => return self.fail(out, format!("handshake reply: {e}")),
        };
        match fragment(&reply, self.packet_size) {
            Ok(p) => out.send.extend(p),
            Err(e) => return self.fail(out, format!("handshake reply: {e}")),
        }
        match hs.into_transport() {
            Ok(t) => {
                self.state = State::Ready(Link::new(t));
                out.events.push(PhoneEvent::SessionOpened { helper });
            }
            Err(e) => self.fail(out, format!("handshake: {e}")),
        }
    }

    fn handle_transport(&mut self, wire: &[u8], out: &mut Output<PhoneEvent>) {
        let packet_size = self.packet_size;
        let link = match &mut self.state {
            State::Ready(l) => l,
            _ => return,
        };
        let helper = link.remote_static();
        let msg = match link.open(wire) {
            Ok(m) => m,
            Err(OpenError::Crypto) => {
                return self.fail(out, "message failed authentication (tamper/replay/reorder)".into());
            }
            Err(OpenError::Decode(d)) => {
                if let Ok(p) = link.seal(&d.to_reply(), packet_size) {
                    out.send.extend(p);
                }
                return;
            }
        };

        let reply: Option<Message> = match msg {
            Message::Hello { id, app, .. } => {
                out.events.push(PhoneEvent::Hello { app });
                Some(Message::Hello { id, proto: PROTO_VERSION, app: self.app.clone() })
            }
            Message::Ping { id } => Some(Message::Pong { id }),
            Message::GetCode { id, origin, username, icon } => {
                if !origin.starts_with("https://") {
                    Some(Message::error(id, ErrorCode::Malformed, "origin must be https"))
                } else if self.pending.is_some() {
                    Some(Message::error(id, ErrorCode::Busy, "another request is in progress"))
                } else {
                    self.pending = Some(id);
                    out.events.push(PhoneEvent::ApprovalRequested { id, origin, username, icon });
                    None
                }
            }
            Message::Unpair { .. } => {
                self.paired.retain(|k| k != &helper);
                self.reset();
                out.events.push(PhoneEvent::Unpaired { helper });
                return;
            }
            // Understood but not implemented in milestone 1 (enroll), or phone-to-helper types
            // arriving the wrong way round.
            Message::Enroll { id, .. } => {
                Some(Message::error(id, ErrorCode::Unsupported, "enroll not implemented yet"))
            }
            Message::Code { id, .. } | Message::Bound { id, .. } => {
                Some(Message::error(id, ErrorCode::Unsupported, "wrong direction"))
            }
            Message::Pong { .. } | Message::Error { .. } => None,
        };
        if let Some(r) = reply {
            self.seal_into(&r, out);
        }
    }

    fn seal_into(&mut self, m: &Message, out: &mut Output<PhoneEvent>) {
        let ps = self.packet_size;
        if let State::Ready(link) = &mut self.state {
            match link.seal(m, ps) {
                Ok(p) => out.send.extend(p),
                Err(e) => out.events.push(PhoneEvent::ChannelError(format!("send: {e}"))),
            }
        }
    }

    fn fail(&mut self, out: &mut Output<PhoneEvent>, why: String) {
        self.reset();
        out.events.push(PhoneEvent::ChannelError(why));
    }

    /// The user approved (biometric succeeded): release the code.
    pub fn approve(
        &mut self,
        id: u64,
        code: &str,
        valid_until_ms: u64,
        label: &str,
        multi: bool,
    ) -> Result<Output<PhoneEvent>, Error> {
        self.take_pending(id)?;
        let mut out = Output::default();
        self.seal_into(
            &Message::Code { id, code: code.into(), valid_until: valid_until_ms, label: label.into(), multi },
            &mut out,
        );
        Ok(out)
    }

    /// The user declined, the biometric failed, or the 60 s timer ran out.
    pub fn deny(&mut self, id: u64, code: ErrorCode) -> Result<Output<PhoneEvent>, Error> {
        self.take_pending(id)?;
        let mut out = Output::default();
        self.seal_into(&Message::Error { id, code, message: None }, &mut out);
        Ok(out)
    }

    fn take_pending(&mut self, id: u64) -> Result<(), Error> {
        if !self.is_ready() || self.pending != Some(id) {
            return Err(if self.is_ready() { Error::NoSuchRequest(id) } else { Error::NotReady });
        }
        self.pending = None;
        Ok(())
    }
}
