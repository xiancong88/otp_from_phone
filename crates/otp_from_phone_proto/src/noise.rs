//! Section 4: the Noise secure channel. All crypto is `snow`; nothing is hand-rolled.
//!
//! * Pairing:      `Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s`, PSK = 32-byte secret from the QR code.
//! * Reconnection: `Noise_IK_25519_ChaChaPoly_BLAKE2s`, initiator (helper) knows the phone's key.
//! * Prologue `OTP_FROM_PHONE/1` is bound into both, so a version mismatch fails the handshake.

use snow::params::DHChoice;
use snow::resolvers::{CryptoResolver, DefaultResolver};
use snow::{Builder, HandshakeState, TransportState};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub const PROLOGUE: &[u8] = b"OTP_FROM_PHONE/1";
pub const PATTERN_IK: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
pub const PATTERN_XXPSK3: &str = "Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s";

/// Poly1305 tag appended to every transport message.
pub const TAG_LEN: usize = 16;
/// Largest plaintext whose ciphertext still fits the 4096-byte message limit.
pub const MAX_PLAINTEXT: usize = crate::frag::MAX_MESSAGE - TAG_LEN;

pub type PublicKey = [u8; 32];

#[derive(Debug, Error)]
pub enum NoiseError {
    #[error("noise: {0}")]
    Snow(#[from] snow::Error),
    #[error("plaintext of {0} bytes exceeds the {MAX_PLAINTEXT} byte limit")]
    TooLarge(usize),
    #[error("handshake not finished")]
    NotFinished,
}

/// A long-term X25519 key pair. The private half is wiped on drop.
#[derive(Clone, ZeroizeOnDrop)]
pub struct Keypair {
    private: [u8; 32],
    #[zeroize(skip)]
    public: PublicKey,
}

impl Keypair {
    pub fn generate() -> Result<Self, NoiseError> {
        let kp = Builder::new(PATTERN_IK.parse()?).generate_keypair()?;
        let mut private = [0u8; 32];
        private.copy_from_slice(&kp.private);
        let mut public = [0u8; 32];
        public.copy_from_slice(&kp.public);
        Ok(Self { private, public })
    }

    pub fn from_private(private: [u8; 32]) -> Self {
        let mut dh = DefaultResolver
            .resolve_dh(&DHChoice::Curve25519)
            .expect("default resolver has Curve25519");
        dh.set(&private);
        let mut public = [0u8; 32];
        public.copy_from_slice(dh.pubkey());
        Self { private, public }
    }

    pub fn public(&self) -> PublicKey {
        self.public
    }

    /// For persisting to the platform key store. Handle with care.
    pub fn private_bytes(&self) -> [u8; 32] {
        self.private
    }
}

impl std::fmt::Debug for Keypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Keypair(public={:02x?}..)", &self.public[..4])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Initiator,
    Responder,
}

pub struct Handshake {
    state: HandshakeState,
}

impl Handshake {
    // -- IK (reconnection) --------------------------------------------------------------------

    /// Helper side: opens with the phone's static key learned during pairing.
    pub fn ik_initiator(local: &Keypair, remote_public: &PublicKey) -> Result<Self, NoiseError> {
        let state = Builder::new(PATTERN_IK.parse()?)
            .prologue(PROLOGUE)
            .local_private_key(&local.private)
            .remote_public_key(remote_public)
            .build_initiator()?;
        Ok(Self { state })
    }

    /// Phone side. After `read_message` the caller MUST check [`Handshake::remote_static`] against
    /// its paired-helpers list before calling `write_message`; unknown keys get no response.
    pub fn ik_responder(local: &Keypair) -> Result<Self, NoiseError> {
        let state = Builder::new(PATTERN_IK.parse()?)
            .prologue(PROLOGUE)
            .local_private_key(&local.private)
            .build_responder()?;
        Ok(Self { state })
    }

    // -- XXpsk3 (pairing) ---------------------------------------------------------------------

    pub fn xxpsk3_initiator(local: &Keypair, psk: &[u8; 32]) -> Result<Self, NoiseError> {
        let state = Builder::new(PATTERN_XXPSK3.parse()?)
            .prologue(PROLOGUE)
            .psk(3, psk)
            .local_private_key(&local.private)
            .build_initiator()?;
        Ok(Self { state })
    }

    pub fn xxpsk3_responder(local: &Keypair, psk: &[u8; 32]) -> Result<Self, NoiseError> {
        let state = Builder::new(PATTERN_XXPSK3.parse()?)
            .prologue(PROLOGUE)
            .psk(3, psk)
            .local_private_key(&local.private)
            .build_responder()?;
        Ok(Self { state })
    }

    // -- driving ------------------------------------------------------------------------------

    pub fn write_message(&mut self, payload: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let mut out = vec![0u8; 65535];
        let n = self.state.write_message(payload, &mut out)?;
        out.truncate(n);
        Ok(out)
    }

    pub fn read_message(&mut self, msg: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let mut out = vec![0u8; 65535];
        let n = self.state.read_message(msg, &mut out)?;
        out.truncate(n);
        Ok(out)
    }

    pub fn is_finished(&self) -> bool {
        self.state.is_handshake_finished()
    }

    /// The peer's static public key, once it has been received.
    pub fn remote_static(&self) -> Option<PublicKey> {
        self.state.get_remote_static().and_then(|s| s.try_into().ok())
    }

    pub fn into_transport(self) -> Result<Transport, NoiseError> {
        if !self.state.is_handshake_finished() {
            return Err(NoiseError::NotFinished);
        }
        let remote = self.remote_static().ok_or(NoiseError::NotFinished)?;
        Ok(Transport { state: self.state.into_transport_mode()?, remote })
    }
}

/// An established session. Stateful nonces: replayed or reordered messages fail to decrypt.
pub struct Transport {
    state: TransportState,
    remote: PublicKey,
}

impl Transport {
    pub fn remote_static(&self) -> PublicKey {
        self.remote
    }

    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if plaintext.len() > MAX_PLAINTEXT {
            return Err(NoiseError::TooLarge(plaintext.len()));
        }
        let mut out = vec![0u8; plaintext.len() + TAG_LEN];
        let n = self.state.write_message(plaintext, &mut out)?;
        out.truncate(n);
        Ok(out)
    }

    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let mut out = vec![0u8; ciphertext.len()];
        let n = self.state.read_message(ciphertext, &mut out)?;
        out.truncate(n);
        Ok(out)
    }
}

/// Wipe helper for callers holding raw secrets (e.g. the pairing PSK).
pub fn wipe(secret: &mut [u8]) {
    secret.zeroize();
}

/// Fixed keys for the milestone-1 spike. **Insecure, public, never ship.** They let the helper and
/// the phone app complete an `IK` handshake with no pairing flow in place yet.
pub mod dev {
    use super::Keypair;
    pub fn helper_keypair() -> Keypair {
        Keypair::from_private([0xA1; 32])
    }
    pub fn phone_keypair() -> Keypair {
        Keypair::from_private([0xB2; 32])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ik_pair() -> (Transport, Transport) {
        let (h, p) = (Keypair::generate().unwrap(), Keypair::generate().unwrap());
        let mut i = Handshake::ik_initiator(&h, &p.public()).unwrap();
        let mut r = Handshake::ik_responder(&p).unwrap();
        let m1 = i.write_message(b"").unwrap();
        r.read_message(&m1).unwrap();
        assert_eq!(r.remote_static(), Some(h.public()));
        let m2 = r.write_message(b"").unwrap();
        i.read_message(&m2).unwrap();
        (i.into_transport().unwrap(), r.into_transport().unwrap())
    }

    #[test]
    fn ik_roundtrip_both_directions() {
        let (mut i, mut r) = ik_pair();
        let c = i.encrypt(b"ping").unwrap();
        assert_eq!(r.decrypt(&c).unwrap(), b"ping");
        let c = r.encrypt(b"pong").unwrap();
        assert_eq!(i.decrypt(&c).unwrap(), b"pong");
    }

    #[test]
    fn replay_and_reorder_rejected() {
        let (mut i, mut r) = ik_pair();
        let c1 = i.encrypt(b"one").unwrap();
        let c2 = i.encrypt(b"two").unwrap();
        assert!(r.decrypt(&c2).is_err(), "out of order");
        assert_eq!(r.decrypt(&c1).unwrap(), b"one");
        assert!(r.decrypt(&c1).is_err(), "replay");
    }

    #[test]
    fn tamper_rejected() {
        let (mut i, mut r) = ik_pair();
        let mut c = i.encrypt(b"secret").unwrap();
        c[0] ^= 1;
        assert!(r.decrypt(&c).is_err());
    }

    #[test]
    fn fresh_session_keys_each_connection() {
        let (h, p) = (Keypair::generate().unwrap(), Keypair::generate().unwrap());
        let mut ct = Vec::new();
        for _ in 0..2 {
            let mut i = Handshake::ik_initiator(&h, &p.public()).unwrap();
            let mut r = Handshake::ik_responder(&p).unwrap();
            let m1 = i.write_message(b"").unwrap();
            r.read_message(&m1).unwrap();
            let m2 = r.write_message(b"").unwrap();
            i.read_message(&m2).unwrap();
            ct.push(i.into_transport().unwrap().encrypt(b"same").unwrap());
        }
        assert_ne!(ct[0], ct[1]);
    }

    #[test]
    fn ik_wrong_responder_key_fails() {
        let (h, p, other) = (
            Keypair::generate().unwrap(),
            Keypair::generate().unwrap(),
            Keypair::generate().unwrap(),
        );
        // Initiator believes it is talking to `p`, but the responder holds `other`.
        let mut i = Handshake::ik_initiator(&h, &p.public()).unwrap();
        let mut r = Handshake::ik_responder(&other).unwrap();
        let m1 = i.write_message(b"").unwrap();
        assert!(r.read_message(&m1).is_err());
    }

    #[test]
    fn xxpsk3_pairing_exchanges_static_keys() {
        let (h, p) = (Keypair::generate().unwrap(), Keypair::generate().unwrap());
        let psk = [7u8; 32];
        let mut i = Handshake::xxpsk3_initiator(&h, &psk).unwrap();
        let mut r = Handshake::xxpsk3_responder(&p, &psk).unwrap();
        let m1 = i.write_message(b"").unwrap();
        r.read_message(&m1).unwrap();
        let m2 = r.write_message(b"").unwrap();
        i.read_message(&m2).unwrap();
        let m3 = i.write_message(b"").unwrap();
        r.read_message(&m3).unwrap();
        assert_eq!(i.remote_static(), Some(p.public()));
        assert_eq!(r.remote_static(), Some(h.public()));
        assert!(i.is_finished() && r.is_finished());
    }

    #[test]
    fn xxpsk3_wrong_psk_fails() {
        let (h, p) = (Keypair::generate().unwrap(), Keypair::generate().unwrap());
        let mut i = Handshake::xxpsk3_initiator(&h, &[1u8; 32]).unwrap();
        let mut r = Handshake::xxpsk3_responder(&p, &[2u8; 32]).unwrap();
        let m1 = i.write_message(b"").unwrap();
        r.read_message(&m1).unwrap();
        let m2 = r.write_message(b"").unwrap();
        // The PSK is mixed in at message 3 (and its tag fails there).
        i.read_message(&m2).ok();
        let m3 = i.write_message(b"").unwrap();
        assert!(r.read_message(&m3).is_err());
    }

    #[test]
    fn plaintext_limit() {
        let (mut i, _r) = ik_pair();
        assert!(i.encrypt(&vec![0; MAX_PLAINTEXT]).is_ok());
        assert!(matches!(i.encrypt(&vec![0; MAX_PLAINTEXT + 1]), Err(NoiseError::TooLarge(_))));
    }

    #[test]
    fn dev_keys_are_deterministic() {
        assert_eq!(dev::phone_keypair().public(), dev::phone_keypair().public());
        assert_ne!(dev::phone_keypair().public(), dev::helper_keypair().public());
    }
}
