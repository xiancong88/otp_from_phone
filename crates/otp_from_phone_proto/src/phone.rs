//! Phone side (GATT server / Noise responder), sans-IO.
//!
//! The host (Android) feeds in packets written to `REQ`, sends `Output::send` as notifications on
//! `RSP`, and reacts to events. For `get_code` the engine does *not* answer by itself: it raises
//! [`PhoneEvent::ApprovalRequested`] and waits for the host to call [`PhoneEngine::approve`] (after
//! the biometric) or [`PhoneEngine::deny`].
//!
//! Anyone in radio range can open a connection, so each connection (named by the host, e.g. by its
//! Bluetooth address) has its own state: what one does never touches another's session. Requests are
//! answered by a handle the phone makes up, never reused, so an approval left over from a dead
//! connection can't answer a later request.

use crate::frag::{fragment, packet_size_for_mtu, Reassembler, DEFAULT_PACKET_SIZE};
use crate::link::{Error, Link, OpenError, Output};
use crate::msg::{ErrorCode, Message, PROTO_VERSION};
use crate::noise::{wipe, Handshake, Keypair, PublicKey};
use crate::pairing::MAX_FAILED_ATTEMPTS;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhoneEvent {
    /// A known helper is connected, proven by its first authenticated message. (Its first handshake
    /// message alone proves nothing: anyone who recorded it can send it again.)
    SessionOpened { helper: PublicKey },
    /// Valid IK handshake from a key that is not in the paired list. No reply was sent.
    UnknownHelperRejected { helper: PublicKey },
    Hello { app: String },
    /// Show the approval UI for this origin; then call `approve` or `deny` with the same `id`: the
    /// phone's own handle for this request, unique across connections and never used again.
    /// `icon`: the site's icon (PNG) if the browser sent one; display only.
    ApprovalRequested { id: u64, origin: String, username: Option<String>, icon: Option<Vec<u8>> },
    /// Request `id` can't be answered any more: its connection is gone, or the computer gave it up.
    /// Take its approval UI down.
    RequestCancelled { id: u64 },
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
    /// `confirmed`: the helper has sent something only it could have, so this is not a replay.
    Ready { link: Link, confirmed: bool },
}

struct PairingMode {
    psk: [u8; 32],
    failures: u8,
}

/// One BLE connection.
struct Conn {
    /// `None` until negotiated.
    mtu: Option<usize>,
    rx: Reassembler,
    state: State,
    last_used: u64,
}

impl Conn {
    fn new() -> Self {
        Self { mtu: None, rx: Reassembler::new(), state: State::Idle, last_used: 0 }
    }

    /// Forget the session and any partial message. The MTU belongs to the connection, so it stays.
    fn reset(&mut self) {
        self.state = State::Idle;
        self.rx.reset();
    }

    fn packet_size(&self) -> usize {
        self.mtu.map_or(DEFAULT_PACKET_SIZE, packet_size_for_mtu)
    }

    fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready { confirmed: true, .. })
    }

    fn helper(&self) -> Option<PublicKey> {
        match &self.state {
            State::Ready { link, .. } => Some(link.remote_static()),
            _ => None,
        }
    }
}

/// The `get_code` waiting for the user.
struct Pending {
    /// Our handle, what the host sees.
    id: u64,
    conn: String,
    /// The helper's id, echoed in the reply. Restarts at 1 with every session.
    wire_id: u64,
}

/// Connections remembered at once. Phones serve fewer; this bounds what strangers can make us keep
/// when their disconnects are never reported.
const MAX_CONNS: usize = 8;

pub struct PhoneEngine {
    keys: Keypair,
    paired: Vec<PublicKey>,
    app: String,
    conns: HashMap<String, Conn>,
    /// Counts up with every use of a connection, to find the least recently used.
    uses: u64,
    /// One request at a time, whichever computer it came from.
    pending: Option<Pending>,
    next_id: u64,
    pairing: Option<PairingMode>,
}

/// Where request handles start: random, so an approval screen that outlived the app's process
/// doesn't hold a handle the new process gives out again. Fits an `i32` with room to count up.
fn first_id() -> u64 {
    let mut b = [0u8; 4];
    getrandom::getrandom(&mut b).expect("the operating system's random numbers");
    u64::from(u32::from_le_bytes(b) >> 2) + 1
}

impl PhoneEngine {
    pub fn new(keys: Keypair, paired_helpers: Vec<PublicKey>, app_version: &str) -> Self {
        Self {
            keys,
            paired: paired_helpers,
            app: app_version.to_string(),
            conns: HashMap::new(),
            uses: 0,
            pending: None,
            next_id: first_id(),
            pairing: None,
        }
    }

    // ---- pairing mode (PROTOCOL.md section 5) ---------------------------------------------

    /// The user scanned the QR and confirmed: accept exactly one `XXpsk3` handshake with this PSK.
    /// Drops every current session. While open, `IK` reconnects are not served. The host must call
    /// [`PhoneEngine::cancel_pairing`] after 120 s.
    pub fn begin_pairing(&mut self, psk: [u8; 32]) -> Output<PhoneEvent> {
        let mut out = Output::default();
        self.drop_sessions(|_| true, &mut out);
        self.cancel_pairing();
        self.pairing = Some(PairingMode { psk, failures: 0 });
        out
    }

    /// Expiry, user cancel, or lock-out. Wipes the PSK.
    pub fn cancel_pairing(&mut self) {
        if let Some(mut p) = self.pairing.take() {
            wipe(&mut p.psk);
        }
        for c in self.conns.values_mut().filter(|c| matches!(c.state, State::PairingMsg3(_))) {
            c.state = State::Idle;
        }
    }

    pub fn is_pairing(&self) -> bool {
        self.pairing.is_some()
    }

    // ---- connections ----------------------------------------------------------------------

    /// Call with the negotiated ATT MTU (`onMtuChanged`).
    pub fn set_mtu(&mut self, conn: &str, att_mtu: usize) -> Output<PhoneEvent> {
        self.with_conn(conn, |_, c, _| c.mtu = Some(att_mtu))
    }

    /// Replace the trusted helpers. Sessions with any other helper end.
    pub fn set_paired_helpers(&mut self, keys: Vec<PublicKey>) -> Output<PhoneEvent> {
        let mut out = Output::default();
        self.drop_sessions(|c| c.helper().is_some_and(|h| !keys.contains(&h)), &mut out);
        self.paired = keys;
        out
    }

    /// `conn` has a session with a paired helper.
    pub fn is_ready(&self, conn: &str) -> bool {
        self.conns.get(conn).is_some_and(Conn::is_ready)
    }

    /// How many paired helpers are connected now.
    pub fn ready_count(&self) -> usize {
        self.conns.values().filter(|c| c.is_ready()).count()
    }

    /// The helper on `conn` starts over (it subscribed to `RSP`): forget that connection's session,
    /// partial message and pending request. Pairing mode, and its failure count, are not per
    /// connection and stay.
    pub fn restart(&mut self, conn: &str) -> Output<PhoneEvent> {
        self.with_conn(conn, |e, c, out| {
            c.reset();
            e.cancel_pending_on(conn, out);
        })
    }

    /// `conn` is closed: forget everything about it.
    pub fn disconnected(&mut self, conn: &str) -> Output<PhoneEvent> {
        let mut out = Output::default();
        self.conns.remove(conn);
        self.cancel_pending_on(conn, &mut out);
        out
    }

    /// Run `f` on one connection (new if unknown), held out of the map so `f` can use both.
    fn with_conn(
        &mut self,
        conn: &str,
        f: impl FnOnce(&mut Self, &mut Conn, &mut Output<PhoneEvent>),
    ) -> Output<PhoneEvent> {
        let mut out = Output::default();
        let mut c = self.conns.remove(conn).unwrap_or_else(|| {
            self.make_room(&mut out);
            Conn::new()
        });
        self.uses += 1;
        c.last_used = self.uses;
        f(self, &mut c, &mut out);
        self.conns.insert(conn.to_string(), c);
        out
    }

    /// Before adding a connection: drop the least recently used one if full, strangers first.
    fn make_room(&mut self, out: &mut Output<PhoneEvent>) {
        if self.conns.len() < MAX_CONNS {
            return;
        }
        let oldest = self.conns.iter().min_by_key(|(_, c)| (c.is_ready(), c.last_used)).map(|(id, _)| id.clone());
        if let Some(id) = oldest {
            self.conns.remove(&id);
            self.cancel_pending_on(&id, out);
        }
    }

    fn drop_sessions(&mut self, which: impl Fn(&Conn) -> bool, out: &mut Output<PhoneEvent>) {
        let mut dropped = Vec::new();
        for (id, c) in self.conns.iter_mut().filter(|(_, c)| which(c)) {
            c.reset();
            dropped.push(id.clone());
        }
        dropped.iter().for_each(|id| self.cancel_pending_on(id, out));
    }

    fn cancel_pending_on(&mut self, conn: &str, out: &mut Output<PhoneEvent>) {
        if let Some(p) = self.pending.take_if(|p| p.conn == conn) {
            out.events.push(PhoneEvent::RequestCancelled { id: p.id });
        }
    }

    /// Feed one packet written to `REQ` on `conn`. The output is for the same connection.
    pub fn on_packet(&mut self, conn: &str, packet: &[u8]) -> Output<PhoneEvent> {
        self.with_conn(conn, |e, c, out| {
            let wire = match c.rx.push(packet) {
                Ok(Some(w)) => w,
                Ok(None) => return,
                Err(err) => return e.fail(conn, c, out, format!("framing: {err}")),
            };
            match std::mem::replace(&mut c.state, State::Idle) {
                State::Idle if e.pairing.is_some() => e.handle_pairing_msg1(conn, c, &wire, out),
                State::Idle => e.handle_handshake(conn, c, &wire, out),
                State::PairingMsg3(hs) => e.handle_pairing_msg3(c, hs, &wire, out),
                State::Ready { link, confirmed } => e.handle_transport(conn, c, link, confirmed, &wire, out),
            }
        })
    }

    // The handlers below run with `c.state` already taken (`Idle`); each sets the next state.

    fn handle_pairing_msg1(&mut self, conn: &str, c: &mut Conn, wire: &[u8], out: &mut Output<PhoneEvent>) {
        let psk = match &self.pairing {
            Some(p) => p.psk,
            None => return,
        };
        let mut hs = match Handshake::xxpsk3_responder(&self.keys, &psk) {
            Ok(h) => h,
            Err(e) => return self.fail(conn, c, out, format!("pairing setup: {e}")),
        };
        // XX message 1 is just the ephemeral key. Anything riding along (e.g. a 96-byte `IK`
        // message from an already-paired helper) is not a pairing attempt. It is not counted as a
        // failed attempt either: only message 3 proves PSK knowledge, so junk cannot burn the budget.
        match hs.read_message(wire) {
            Ok(payload) if payload.is_empty() => {}
            _ => return self.fail(conn, c, out, "not a pairing handshake".into()),
        }
        let reply = match hs.write_message(&[]) {
            Ok(r) => r,
            Err(e) => return self.fail(conn, c, out, format!("pairing reply: {e}")),
        };
        match fragment(&reply, c.packet_size()) {
            Ok(p) => out.send.extend(p),
            Err(e) => return self.fail(conn, c, out, format!("pairing reply: {e}")),
        }
        c.state = State::PairingMsg3(hs);
    }

    fn handle_pairing_msg3(&mut self, c: &mut Conn, mut hs: Handshake, wire: &[u8], out: &mut Output<PhoneEvent>) {
        let ok = matches!(hs.read_message(wire), Ok(p) if p.is_empty()) && hs.is_finished();
        let helper = hs.remote_static();
        match (ok, helper) {
            (true, Some(helper)) => match hs.into_transport() {
                Ok(t) => {
                    if !self.paired.contains(&helper) {
                        self.paired.push(helper);
                    }
                    self.cancel_pairing(); // single use: wipes the PSK
                    c.rx.reset();
                    // Message 3 answers our own fresh message 2, so it can't be a replay.
                    self.drop_sessions(|o| o.helper() == Some(helper), out);
                    c.state = State::Ready { link: Link::new(t), confirmed: true };
                    out.events.push(PhoneEvent::Paired { helper });
                    out.events.push(PhoneEvent::SessionOpened { helper });
                }
                Err(e) => self.pairing_attempt_failed(c, out, format!("pairing: {e}")),
            },
            _ => self.pairing_attempt_failed(c, out, "pairing handshake failed authentication".into()),
        }
    }

    fn pairing_attempt_failed(&mut self, c: &mut Conn, out: &mut Output<PhoneEvent>, why: String) {
        c.reset();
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

    fn handle_handshake(&mut self, conn: &str, c: &mut Conn, wire: &[u8], out: &mut Output<PhoneEvent>) {
        let mut hs = match Handshake::ik_responder(&self.keys) {
            Ok(h) => h,
            Err(e) => return self.fail(conn, c, out, format!("handshake setup: {e}")),
        };
        if hs.read_message(wire).is_err() {
            // Wrong prologue/version, wrong phone key, or garbage: nothing to say to them.
            return self.fail(conn, c, out, "handshake message 1 rejected".into());
        }
        let helper = match hs.remote_static() {
            Some(k) => k,
            None => return self.fail(conn, c, out, "handshake without static key".into()),
        };
        if !self.paired.contains(&helper) {
            out.events.push(PhoneEvent::UnknownHelperRejected { helper });
            return; // silent: no response at all
        }
        let reply = match hs.write_message(&[]) {
            Ok(r) => r,
            Err(e) => return self.fail(conn, c, out, format!("handshake reply: {e}")),
        };
        match fragment(&reply, c.packet_size()) {
            Ok(p) => out.send.extend(p),
            Err(e) => return self.fail(conn, c, out, format!("handshake reply: {e}")),
        }
        match hs.into_transport() {
            Ok(t) => c.state = State::Ready { link: Link::new(t), confirmed: false },
            Err(e) => self.fail(conn, c, out, format!("handshake: {e}")),
        }
    }

    fn handle_transport(
        &mut self,
        conn: &str,
        c: &mut Conn,
        mut link: Link,
        confirmed: bool,
        wire: &[u8],
        out: &mut Output<PhoneEvent>,
    ) {
        let helper = link.remote_static();
        let msg = match link.open(wire) {
            Ok(m) => Ok(m),
            Err(OpenError::Crypto) => {
                return self.fail(conn, c, out, "message failed authentication (tamper/replay/reorder)".into());
            }
            Err(OpenError::Decode(d)) => Err(d),
        };
        if !confirmed {
            // A computer has one session, the newest: it may have reconnected before its old link
            // was reported dead, and that link must not keep a request pending.
            self.drop_sessions(|o| o.helper() == Some(helper), out);
            out.events.push(PhoneEvent::SessionOpened { helper });
        }

        let reply: Option<Message> = match msg {
            Err(d) => Some(d.to_reply()),
            Ok(Message::Hello { id, app, .. }) => {
                out.events.push(PhoneEvent::Hello { app });
                let mtu = c.mtu.and_then(|m| u16::try_from(m).ok());
                Some(Message::Hello { id, proto: PROTO_VERSION, app: self.app.clone(), mtu })
            }
            Ok(Message::Ping { id }) => Some(Message::Pong { id }),
            Ok(Message::GetCode { id, origin, username, icon }) => {
                if !origin.starts_with("https://") {
                    Some(Message::error(id, ErrorCode::Malformed, "origin must be https"))
                } else if self.pending.is_some() {
                    Some(Message::error(id, ErrorCode::Busy, "another request is in progress"))
                } else {
                    let handle = self.next_id;
                    self.next_id += 1;
                    self.pending = Some(Pending { id: handle, conn: conn.to_string(), wire_id: id });
                    out.events.push(PhoneEvent::ApprovalRequested { id: handle, origin, username, icon });
                    None
                }
            }
            Ok(Message::Unpair { .. }) => {
                self.paired.retain(|k| k != &helper);
                self.cancel_pending_on(conn, out);
                self.drop_sessions(|o| o.helper() == Some(helper), out);
                c.reset();
                out.events.push(PhoneEvent::Unpaired { helper });
                return;
            }
            Ok(Message::Cancel { request, .. }) => {
                if self.pending.as_ref().is_some_and(|p| p.wire_id == request) {
                    self.cancel_pending_on(conn, out);
                }
                None
            }
            // Understood but not implemented in milestone 1 (enroll), or phone-to-helper types
            // arriving the wrong way round.
            Ok(Message::Enroll { id, .. }) => {
                Some(Message::error(id, ErrorCode::Unsupported, "enroll not implemented yet"))
            }
            Ok(Message::Code { id, .. } | Message::Bound { id, .. }) => {
                Some(Message::error(id, ErrorCode::Unsupported, "wrong direction"))
            }
            Ok(Message::Pong { .. } | Message::Error { .. }) => None,
        };
        c.state = State::Ready { link, confirmed: true };
        if let Some(r) = reply {
            Self::seal_into(c, &r, out);
        }
    }

    fn seal_into(c: &mut Conn, m: &Message, out: &mut Output<PhoneEvent>) {
        let packet_size = c.packet_size();
        if let State::Ready { link, .. } = &mut c.state {
            match link.seal(m, packet_size) {
                Ok(p) => out.send.extend(p),
                Err(e) => out.events.push(PhoneEvent::ChannelError(format!("send: {e}"))),
            }
        }
    }

    fn fail(&mut self, conn: &str, c: &mut Conn, out: &mut Output<PhoneEvent>, why: String) {
        c.reset();
        self.cancel_pending_on(conn, out);
        out.events.push(PhoneEvent::ChannelError(why));
    }

    // ---- answers --------------------------------------------------------------------------

    /// The user approved (biometric succeeded): release the code. Returns the connection to send the
    /// output on. Fails, releasing nothing, if request `id` is no longer the one waiting.
    pub fn approve(
        &mut self,
        id: u64,
        code: &str,
        valid_until_ms: u64,
        label: &str,
        multi: bool,
    ) -> Result<(String, Output<PhoneEvent>), Error> {
        self.answer(id, |id| Message::Code {
            id,
            code: code.into(),
            valid_until: valid_until_ms,
            label: label.into(),
            multi,
        })
    }

    /// The user declined, the biometric failed, or the 60 s timer ran out.
    pub fn deny(&mut self, id: u64, code: ErrorCode) -> Result<(String, Output<PhoneEvent>), Error> {
        self.answer(id, |id| Message::Error { id, code, message: None })
    }

    fn answer(&mut self, id: u64, make: impl FnOnce(u64) -> Message) -> Result<(String, Output<PhoneEvent>), Error> {
        let p = self.pending.take_if(|p| p.id == id).ok_or(Error::NoSuchRequest(id))?;
        let c = self.conns.get_mut(&p.conn).ok_or(Error::NotReady)?;
        let mut out = Output::default();
        Self::seal_into(c, &make(p.wire_id), &mut out);
        Ok((p.conn, out))
    }
}
