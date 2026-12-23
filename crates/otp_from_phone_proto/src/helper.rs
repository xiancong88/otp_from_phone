//! Laptop side (GATT central / Noise initiator), sans-IO.
//!
//! Host flow: connect + subscribe, then `start()` and write the returned packets to `REQ`.
//! Feed every notification from `RSP` to `on_packet`. Once `HelperEvent::Ready` fires, call
//! `request_code`.

use crate::frag::{fragment, packet_size_for_mtu, Reassembler, DEFAULT_PACKET_SIZE};
use crate::link::{Error, Link, OpenError, Output};
use crate::msg::{ErrorCode, Message, PROTO_VERSION};
use crate::noise::{wipe, Handshake, Keypair, PublicKey};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperEvent {
    /// Pairing confirmed by the phone's first authenticated reply: persist this phone key. Never
    /// emitted if the phone rejected the PSK, even though `Ready` fires first (the helper cannot
    /// tell until the phone answers).
    Paired { phone: PublicKey },
    /// Handshake complete; `hello` has been queued in `Output::send`.
    Ready,
    Hello { app: String },
    /// `multi`: several accounts are linked to this site on the phone.
    Code { id: u64, code: String, valid_until: u64, label: String, multi: bool },
    Error { id: u64, code: ErrorCode, message: Option<String> },
    Pong { id: u64 },
    Unpaired,
    /// Anything else the phone sent that the host may want to see.
    Other(Message),
    /// Failed authentication or garbage. The session is dead; reconnect.
    ChannelError(String),
}

enum State {
    Init,
    AwaitingMsg2(Handshake),
    /// `XXpsk3`: sent message 1, waiting for message 2.
    PairingMsg2(Handshake),
    Ready(Link),
    Dead,
}

pub struct HelperEngine {
    keys: Keypair,
    /// Known after pairing (or from storage). `None` while pairing a new phone.
    phone: Option<PublicKey>,
    /// One-time pairing secret; `Some` only in pairing mode.
    psk: Option<[u8; 32]>,
    /// Phone key learned in a pairing handshake, not yet confirmed: the phone proves it accepted
    /// our message 3 only by answering with its first authenticated message.
    unconfirmed: Option<PublicKey>,
    app: String,
    packet_size: usize,
    rx: Reassembler,
    state: State,
    next_id: u64,
}

impl HelperEngine {
    pub fn new(keys: Keypair, phone_public: PublicKey, app_version: &str) -> Self {
        Self {
            keys,
            phone: Some(phone_public),
            psk: None,
            unconfirmed: None,
            app: app_version.to_string(),
            packet_size: DEFAULT_PACKET_SIZE,
            rx: Reassembler::new(),
            state: State::Init,
            next_id: 1,
        }
    }

    /// Pair with a new phone using the PSK from the QR code (`Noise_XXpsk3`). On success the engine
    /// emits [`HelperEvent::Paired`] and carries on as a normal session; later connections use
    /// [`HelperEngine::new`] with the stored phone key.
    pub fn new_pairing(keys: Keypair, psk: [u8; 32], app_version: &str) -> Self {
        let mut e = Self::new(keys, [0u8; 32], app_version);
        e.phone = None;
        e.psk = Some(psk);
        e
    }

    pub fn set_mtu(&mut self, att_mtu: usize) {
        self.packet_size = packet_size_for_mtu(att_mtu);
    }

    pub fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready(_))
    }

    /// Begin (or restart, after a reconnect) the handshake: `IK` normally, `XXpsk3` in pairing mode.
    /// Returns handshake message 1.
    pub fn start(&mut self) -> Result<Vec<Vec<u8>>, Error> {
        self.rx.reset();
        if let Some(psk) = &self.psk {
            let mut hs = Handshake::xxpsk3_initiator(&self.keys, psk)?;
            let m1 = hs.write_message(&[])?;
            self.state = State::PairingMsg2(hs);
            return Ok(fragment(&m1, self.packet_size)?);
        }
        let phone = self.phone.ok_or(Error::NotPaired)?;
        let mut hs = Handshake::ik_initiator(&self.keys, &phone)?;
        let m1 = hs.write_message(&[])?;
        self.state = State::AwaitingMsg2(hs);
        Ok(fragment(&m1, self.packet_size)?)
    }

    /// Feed one notification from `RSP`.
    pub fn on_packet(&mut self, packet: &[u8]) -> Output<HelperEvent> {
        let mut out = Output::default();
        let wire = match self.rx.push(packet) {
            Ok(Some(w)) => w,
            Ok(None) => return out,
            Err(e) => {
                out.events.push(HelperEvent::ChannelError(format!("framing: {e}")));
                return out;
            }
        };
        match std::mem::replace(&mut self.state, State::Dead) {
            State::AwaitingMsg2(mut hs) => {
                if hs.read_message(&wire).is_err() || !hs.is_finished() {
                    out.events.push(HelperEvent::ChannelError("handshake message 2 rejected".into()));
                    return out;
                }
                match hs.into_transport() {
                    // The responder's static key must be the one we pinned.
                    Ok(t) if Some(t.remote_static()) == self.phone => {
                        self.state = State::Ready(Link::new(t));
                        out.events.push(HelperEvent::Ready);
                        let id = self.alloc_id();
                        let hello = Message::Hello { id, proto: PROTO_VERSION, app: self.app.clone(), mtu: None };
                        self.seal_into(&hello, &mut out);
                    }
                    _ => out.events.push(HelperEvent::ChannelError("phone key mismatch".into())),
                }
            }
            State::PairingMsg2(mut hs) => {
                let m3 = match hs.read_message(&wire).and_then(|_| hs.write_message(&[])) {
                    Ok(m) => m,
                    Err(_) => {
                        out.events.push(HelperEvent::ChannelError(
                            "pairing rejected (wrong or expired QR code, or phone not in pairing mode)".into(),
                        ));
                        return out;
                    }
                };
                let phone = hs.remote_static();
                match (hs.into_transport(), phone, fragment(&m3, self.packet_size)) {
                    (Ok(t), Some(phone), Ok(frags)) => {
                        out.send.extend(frags);
                        self.unconfirmed = Some(phone);
                        if let Some(mut psk) = self.psk.take() {
                            wipe(&mut psk); // single use
                        }
                        self.state = State::Ready(Link::new(t));
                        out.events.push(HelperEvent::Ready);
                        let id = self.alloc_id();
                        let hello = Message::Hello { id, proto: PROTO_VERSION, app: self.app.clone(), mtu: None };
                        self.seal_into(&hello, &mut out);
                    }
                    _ => out.events.push(HelperEvent::ChannelError("pairing failed".into())),
                }
            }
            State::Ready(mut link) => {
                let ps = self.packet_size;
                match link.open(&wire) {
                    Ok(m) => {
                        // First authenticated reply after an XXpsk3 handshake: the phone accepted
                        // the PSK. Only now is it safe for the host to persist the phone's key.
                        if let Some(phone) = self.unconfirmed.take() {
                            self.phone = Some(phone);
                            out.events.push(HelperEvent::Paired { phone });
                        }
                        let ev = match m {
                            Message::Hello { app, mtu, .. } => {
                                // Unless the host knows better: larger packets from here on.
                                if let (Some(mtu), DEFAULT_PACKET_SIZE) = (mtu, self.packet_size) {
                                    self.set_mtu(mtu.into());
                                }
                                HelperEvent::Hello { app }
                            }
                            Message::Code { id, code, valid_until, label, multi } => {
                                HelperEvent::Code { id, code, valid_until, label, multi }
                            }
                            Message::Error { id, code, message } => HelperEvent::Error { id, code, message },
                            Message::Pong { id } => HelperEvent::Pong { id },
                            Message::Unpair { .. } => {
                                out.events.push(HelperEvent::Unpaired);
                                return out; // state stays Dead
                            }
                            Message::Ping { id } => {
                                if let Ok(p) = link.seal(&Message::Pong { id }, ps) {
                                    out.send.extend(p);
                                }
                                self.state = State::Ready(link);
                                return out;
                            }
                            other => HelperEvent::Other(other),
                        };
                        out.events.push(ev);
                        self.state = State::Ready(link);
                    }
                    Err(OpenError::Crypto) => out
                        .events
                        .push(HelperEvent::ChannelError("message failed authentication".into())),
                    Err(OpenError::Decode(d)) => {
                        if let Ok(p) = link.seal(&d.to_reply(), ps) {
                            out.send.extend(p);
                        }
                        self.state = State::Ready(link);
                    }
                }
            }
            other @ (State::Init | State::Dead) => self.state = other,
        }
        out
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn seal_into(&mut self, m: &Message, out: &mut Output<HelperEvent>) {
        let ps = self.packet_size;
        if let State::Ready(link) = &mut self.state {
            match link.seal(m, ps) {
                Ok(p) => out.send.extend(p),
                Err(e) => out.events.push(HelperEvent::ChannelError(format!("send: {e}"))),
            }
        }
    }

    fn send_new(&mut self, make: impl FnOnce(u64) -> Message) -> Result<(u64, Vec<Vec<u8>>), Error> {
        if !self.is_ready() {
            return Err(Error::NotReady);
        }
        let id = self.alloc_id();
        let mut out = Output::default();
        self.seal_into(&make(id), &mut out);
        Ok((id, out.send))
    }

    /// Ask the phone for the code for `origin` (`https://…` exactly as the extension read it).
    /// Returns the request id and the packets to write to `REQ`.
    pub fn request_code(
        &mut self,
        origin: &str,
        username: Option<&str>,
    ) -> Result<(u64, Vec<Vec<u8>>), Error> {
        self.request_code_with_icon(origin, username, None)
    }

    /// [`Self::request_code`], also sending the site's icon (small PNG) for the phone to show.
    pub fn request_code_with_icon(
        &mut self,
        origin: &str,
        username: Option<&str>,
        icon: Option<&[u8]>,
    ) -> Result<(u64, Vec<Vec<u8>>), Error> {
        if !origin.starts_with("https://") {
            return Err(Error::InsecureOrigin);
        }
        self.send_new(|id| Message::GetCode {
            id,
            origin: origin.to_string(),
            username: username.map(str::to_string),
            icon: icon.map(<[u8]>::to_vec),
        })
    }

    /// Take back the `get_code` with this id: the phone stops asking the user. Its answer may already
    /// be on the way, so a [`HelperEvent::Code`] with that id can still arrive.
    pub fn cancel(&mut self, request: u64) -> Result<Vec<Vec<u8>>, Error> {
        Ok(self.send_new(|id| Message::Cancel { id, request })?.1)
    }

    pub fn ping(&mut self) -> Result<(u64, Vec<Vec<u8>>), Error> {
        self.send_new(|id| Message::Ping { id })
    }

    pub fn unpair(&mut self) -> Result<Vec<Vec<u8>>, Error> {
        let (_, p) = self.send_new(|id| Message::Unpair { id })?;
        self.state = State::Dead;
        Ok(p)
    }
}
