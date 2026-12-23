//! OTP-over-BLE protocol, draft v1 (see PROTOCOL.md). Shared by the Rust helper and, via
//! UniFFI/cargo-ndk, the Android app, so there is exactly one implementation.
//!
//! * [`frag`]   section 3: packet fragmentation
//! * [`noise`]  section 4: Noise handshakes and transport
//! * [`msg`]    section 6: CBOR application messages
//! * [`helper`] / [`phone`]: sans-IO state machines for each end; callers move bytes to and from BLE.
//! * [`totp`]   section 7: TOTP codes, `otpauth://` links, registrable-domain matching (phone side)
//! * [`websites`] which websites a service signs in on, from a built-in list
//! * [`backup`]   the encrypted backup file
//! * [`migration`] Google Authenticator export codes (`otpauth-migration://`)

pub mod backup;
pub mod frag;
pub mod helper;
pub mod migration;
pub mod msg;
pub mod noise;
pub mod pairing;
pub mod phone;
pub mod totp;
pub mod websites;

mod link;

/// The `Output<E>` type returned by both engines.
pub use link::{Error, Output};
#[doc(hidden)]
pub mod link_output {
    pub use crate::link::Output;
}
