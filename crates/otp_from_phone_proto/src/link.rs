//! Framing shared by both ends: Message <-> CBOR <-> Noise transport <-> packets.

use crate::frag::{fragment, FragError};
use crate::msg::{DecodeError, Message};
use crate::noise::{NoiseError, Transport};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Frag(#[from] FragError),
    #[error(transparent)]
    Noise(#[from] NoiseError),
    #[error("request must be sent over an https origin")]
    InsecureOrigin,
    #[error("link is not ready (handshake not complete)")]
    NotReady,
    #[error("no phone key known: pair first")]
    NotPaired,
    #[error("no pending request with id {0}")]
    NoSuchRequest(u64),
}

pub(crate) enum OpenError {
    /// Authentication failed: tampering, replay, reorder or wrong keys. The session is dead.
    Crypto,
    /// Decrypted fine but the CBOR was not a message we understand.
    Decode(DecodeError),
}

pub(crate) struct Link {
    transport: Transport,
}

impl Link {
    pub fn new(transport: Transport) -> Self {
        Self { transport }
    }

    pub fn remote_static(&self) -> [u8; 32] {
        self.transport.remote_static()
    }

    pub fn seal(&mut self, m: &Message, packet_size: usize) -> Result<Vec<Vec<u8>>, Error> {
        let ct = self.transport.encrypt(&m.encode())?;
        Ok(fragment(&ct, packet_size)?)
    }

    pub fn open(&mut self, wire: &[u8]) -> Result<Message, OpenError> {
        let pt = self.transport.decrypt(wire).map_err(|_| OpenError::Crypto)?;
        Message::decode(&pt).map_err(OpenError::Decode)
    }
}

/// What a state machine hands back after each input: packets to send, and things to tell the app.
#[derive(Debug)]
pub struct Output<E> {
    /// Packets to deliver in order: GATT writes to `REQ` (helper) or notifications on `RSP` (phone).
    pub send: Vec<Vec<u8>>,
    pub events: Vec<E>,
}

impl<E> Default for Output<E> {
    fn default() -> Self {
        Self { send: Vec::new(), events: Vec::new() }
    }
}
