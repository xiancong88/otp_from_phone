//! UniFFI bridge: exposes the phone-side protocol engine to Kotlin.
//!
//! Kotlin bindings are generated from the compiled library (proc-macro mode, no UDL):
//!   cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs build --release -p otp_from_phone_ffi
//!   cargo run -p uniffi-bindgen ... generate --library <libotp_from_phone_ffi.so> --language kotlin
//! See android/README.md for the exact commands.
//!
//! `PhoneEngine` is sans-IO, so this layer is thin: bytes in, bytes + events out. Android calls
//! come from binder threads, hence the Mutex.

use otp_from_phone_proto::backup;
use otp_from_phone_proto::msg::ErrorCode;
#[cfg(test)]
use otp_from_phone_proto::noise::dev;
use otp_from_phone_proto::noise::Keypair;
use otp_from_phone_proto::pairing::Offer;
use otp_from_phone_proto::phone::{PhoneEngine, PhoneEvent as Ev};
use otp_from_phone_proto::totp;
use std::sync::{Arc, Mutex};

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum BridgeError {
    #[error("{reason}")]
    Failed { reason: String },
}

fn fail(e: impl std::fmt::Display) -> BridgeError {
    BridgeError::Failed { reason: e.to_string() }
}

fn key32(v: &[u8]) -> Result<[u8; 32], BridgeError> {
    v.try_into().map_err(|_| fail(format!("key must be 32 bytes, got {}", v.len())))
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum PhoneEvent {
    SessionOpened { helper: Vec<u8> },
    UnknownHelperRejected { helper: Vec<u8> },
    Hello { app: String },
    /// Post a notification; on tap, run the biometric, then call `approve` or `deny` with `id`
    /// (never used again, so a leftover approval can't answer another request).
    /// `icon`: the site's icon (PNG) if the browser sent one; display only.
    ApprovalRequested { id: u64, origin: String, username: Option<String>, icon: Option<Vec<u8>> },
    /// Request `id` can't be answered any more (its connection is gone, or the laptop gave it up): close
    /// its approval screen.
    RequestCancelled { id: u64 },
    Unpaired { helper: Vec<u8> },
    /// Session is reset. Close the GATT connection it came in on.
    ChannelError { reason: String },
    /// Pairing succeeded: persist `helper` (32-byte public key) in the paired list.
    Paired { helper: Vec<u8> },
    /// Wrong PSK. Drop the connection; pairing mode stays open while `remaining > 0`.
    PairingAttemptFailed { remaining: u8 },
    /// Pairing mode ended without success (too many failed attempts).
    PairingClosed { reason: String },
}

impl From<Ev> for PhoneEvent {
    fn from(e: Ev) -> Self {
        match e {
            Ev::SessionOpened { helper } => Self::SessionOpened { helper: helper.to_vec() },
            Ev::UnknownHelperRejected { helper } => Self::UnknownHelperRejected { helper: helper.to_vec() },
            Ev::Hello { app } => Self::Hello { app },
            Ev::ApprovalRequested { id, origin, username, icon } => Self::ApprovalRequested { id, origin, username, icon },
            Ev::RequestCancelled { id } => Self::RequestCancelled { id },
            Ev::Unpaired { helper } => Self::Unpaired { helper: helper.to_vec() },
            Ev::ChannelError(reason) => Self::ChannelError { reason },
            Ev::Paired { helper } => Self::Paired { helper: helper.to_vec() },
            Ev::PairingAttemptFailed { remaining } => Self::PairingAttemptFailed { remaining },
            Ev::PairingClosed { reason } => Self::PairingClosed { reason },
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum DenyReason {
    Denied,
    Timeout,
    LockedOut,
    /// No account on the phone for this site.
    NoMatch,
}

/// What the engine wants done after an input.
#[derive(Debug, Clone, uniffi::Record)]
pub struct Output {
    /// The connection this is about. Empty when it is about none in particular (nothing to send).
    pub conn: String,
    /// Notify `conn` of each of these on `RSP`, in order.
    pub send: Vec<Vec<u8>>,
    pub events: Vec<PhoneEvent>,
}

fn convert(conn: String, o: otp_from_phone_proto::Output<Ev>) -> Output {
    Output { conn, send: o.send, events: o.events.into_iter().map(Into::into).collect() }
}

/// The phone's side of every Bluetooth connection. `conn` names one: the central's address.
#[derive(uniffi::Object)]
pub struct Phone {
    inner: Mutex<PhoneEngine>,
    public: Vec<u8>,
}

#[uniffi::export]
impl Phone {
    /// `private_key`: this phone's 32-byte X25519 key (decrypted from the Keystore-wrapped blob).
    /// `paired_helpers`: 32-byte public keys of paired laptops.
    #[uniffi::constructor]
    pub fn new(
        private_key: Vec<u8>,
        paired_helpers: Vec<Vec<u8>>,
        app_version: String,
    ) -> Result<Arc<Self>, BridgeError> {
        let keys = Keypair::from_private(key32(&private_key)?);
        let paired = paired_helpers.iter().map(|k| key32(k)).collect::<Result<Vec<_>, _>>()?;
        Ok(Self::build(keys, paired, &app_version))
    }

    pub fn public_key(&self) -> Vec<u8> {
        self.public.clone()
    }

    /// The user scanned a pairing QR and confirmed. Starts pairing mode (drops every session).
    /// Call `cancel_pairing` after 120 s. Errors if `uri` is not a valid pairing link.
    pub fn begin_pairing(&self, uri: String) -> Result<Output, BridgeError> {
        let offer = Offer::parse(&uri).map_err(fail)?;
        Ok(convert(String::new(), self.inner.lock().unwrap().begin_pairing(offer.psk)))
    }

    /// Replace the trusted-laptops list (after the user removes one in the UI).
    pub fn set_paired_helpers(&self, helpers: Vec<Vec<u8>>) -> Result<Output, BridgeError> {
        let keys = helpers.iter().map(|k| key32(k)).collect::<Result<Vec<_>, _>>()?;
        Ok(convert(String::new(), self.inner.lock().unwrap().set_paired_helpers(keys)))
    }

    pub fn cancel_pairing(&self) {
        self.inner.lock().unwrap().cancel_pairing();
    }

    pub fn is_pairing(&self) -> bool {
        self.inner.lock().unwrap().is_pairing()
    }

    /// Call from `onMtuChanged`.
    pub fn set_mtu(&self, conn: String, att_mtu: u32) -> Output {
        let o = self.inner.lock().unwrap().set_mtu(&conn, att_mtu as usize);
        convert(conn, o)
    }

    /// How many paired laptops are connected now.
    pub fn connected_count(&self) -> u32 {
        self.inner.lock().unwrap().ready_count() as u32
    }

    /// Call when `conn` subscribes to `RSP`: a laptop does so at the start of every session.
    pub fn restart(&self, conn: String) -> Output {
        let o = self.inner.lock().unwrap().restart(&conn);
        convert(conn, o)
    }

    /// Call when `conn` closes, or is given up on.
    pub fn disconnected(&self, conn: String) -> Output {
        let o = self.inner.lock().unwrap().disconnected(&conn);
        convert(conn, o)
    }

    /// Call with the bytes of every write to `REQ`.
    pub fn on_packet(&self, conn: String, packet: Vec<u8>) -> Output {
        let o = self.inner.lock().unwrap().on_packet(&conn, &packet);
        convert(conn, o)
    }

    /// Biometric succeeded: release the code to the laptop that asked. Errors, releasing nothing, if
    /// request `id` is no longer waiting. `multiple_accounts`: more than one account is linked to
    /// this site (lets the extension offer to remember which one the user signs in with).
    pub fn approve(
        &self,
        id: u64,
        code: String,
        valid_until_ms: u64,
        label: String,
        multiple_accounts: bool,
    ) -> Result<Output, BridgeError> {
        self.inner.lock().unwrap().approve(id, &code, valid_until_ms, &label, multiple_accounts).map(|(c, o)| convert(c, o)).map_err(fail)
    }

    /// Declined, biometric failed/cancelled, or the 60 s timer expired.
    pub fn deny(&self, id: u64, reason: DenyReason) -> Result<Output, BridgeError> {
        let code = match reason {
            DenyReason::Denied => ErrorCode::Denied,
            DenyReason::Timeout => ErrorCode::Timeout,
            DenyReason::LockedOut => ErrorCode::LockedOut,
            DenyReason::NoMatch => ErrorCode::NoMatch,
        };
        self.inner.lock().unwrap().deny(id, code).map(|(c, o)| convert(c, o)).map_err(fail)
    }
}

impl Phone {
    /// Tests only (not exported to Kotlin): fixed public dev keys.
    #[cfg(test)]
    pub fn new_with_dev_keys(app_version: String) -> Arc<Self> {
        Self::build(dev::phone_keypair(), vec![dev::helper_keypair().public()], &app_version)
    }

    fn build(keys: Keypair, paired: Vec<[u8; 32]>, app: &str) -> Arc<Self> {
        let public = keys.public().to_vec();
        Arc::new(Self { inner: Mutex::new(PhoneEngine::new(keys, paired, app)), public })
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct OfferInfo {
    /// The laptop name from the QR code, for the "Pair with <name>?" prompt.
    pub name: String,
}

/// Validate a scanned/pasted pairing link and return what to show the user. Does not start pairing.
#[uniffi::export]
pub fn parse_offer(uri: String) -> Result<OfferInfo, BridgeError> {
    let offer = Offer::parse(&uri).map_err(fail)?;
    Ok(OfferInfo { name: offer.name.clone() })
}

/// A fresh 32-byte private key, for first-run setup (store it Keystore-wrapped).
#[uniffi::export]
pub fn generate_private_key() -> Result<Vec<u8>, BridgeError> {
    Ok(Keypair::generate().map_err(fail)?.private_bytes().to_vec())
}

#[uniffi::export]
pub fn public_key_for(private_key: Vec<u8>) -> Result<Vec<u8>, BridgeError> {
    Ok(Keypair::from_private(key32(&private_key)?).public().to_vec())
}

// ---- TOTP accounts (PROTOCOL.md section 7) ---------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum OtpAlgorithm {
    Sha1,
    Sha256,
    Sha512,
}

impl From<totp::Algorithm> for OtpAlgorithm {
    fn from(a: totp::Algorithm) -> Self {
        match a {
            totp::Algorithm::Sha1 => Self::Sha1,
            totp::Algorithm::Sha256 => Self::Sha256,
            totp::Algorithm::Sha512 => Self::Sha512,
        }
    }
}

impl From<OtpAlgorithm> for totp::Algorithm {
    fn from(a: OtpAlgorithm) -> Self {
        match a {
            OtpAlgorithm::Sha1 => Self::Sha1,
            OtpAlgorithm::Sha256 => Self::Sha256,
            OtpAlgorithm::Sha512 => Self::Sha512,
        }
    }
}

/// A scanned or typed-in account. `secret` is the raw key: encrypt it, then wipe this copy.
#[derive(Debug, Clone, uniffi::Record)]
pub struct OtpAccount {
    pub issuer: String,
    pub account: String,
    pub secret: Vec<u8>,
    pub algorithm: OtpAlgorithm,
    pub digits: u32,
    pub period: u32,
}

impl From<totp::Account> for OtpAccount {
    fn from(a: totp::Account) -> Self {
        Self {
            issuer: a.issuer.clone(),
            account: a.account.clone(),
            secret: a.secret.clone(),
            algorithm: a.algorithm.into(),
            digits: a.digits,
            period: a.period,
        }
    }
}

impl From<OtpAccount> for totp::Account {
    fn from(a: OtpAccount) -> Self {
        Self {
            issuer: a.issuer,
            account: a.account,
            secret: a.secret,
            algorithm: a.algorithm.into(),
            digits: a.digits,
            period: a.period,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct TotpCode {
    pub code: String,
    /// End of the code's period, unix ms.
    pub valid_until_ms: u64,
}

/// Parse an authenticator QR code (`otpauth://totp/...`). Errors explain what is wrong in plain words.
#[uniffi::export]
pub fn parse_otpauth(uri: String) -> Result<OtpAccount, BridgeError> {
    totp::parse_otpauth(&uri).map(Into::into).map_err(fail)
}

/// An account from a typed setup key (SHA-1, 6 digits, 30 s: what sites use when they show a key).
#[uniffi::export]
pub fn account_from_key(issuer: String, account: String, key: String) -> Result<OtpAccount, BridgeError> {
    totp::account_from_key(&issuer, &account, &key).map(Into::into).map_err(fail)
}

/// The code for the period containing `unix_ms`.
#[uniffi::export]
pub fn totp_code(
    secret: Vec<u8>,
    algorithm: OtpAlgorithm,
    digits: u32,
    period: u32,
    unix_ms: u64,
) -> Result<TotpCode, BridgeError> {
    let mut secret = secret;
    let r = totp::totp(&secret, algorithm.into(), digits, period, unix_ms);
    zeroize::Zeroize::zeroize(&mut secret);
    let (code, valid_until_ms) = r.map_err(fail)?;
    Ok(TotpCode { code, valid_until_ms })
}

/// One Google Authenticator export QR code ("Transfer accounts").
#[derive(Debug, Clone, uniffi::Record)]
pub struct MigrationBatch {
    pub accounts: Vec<OtpAccount>,
    /// "Name: reason" for each entry that can't be imported (counter-based, MD5, ...).
    pub skipped: Vec<String>,
    /// 0-based position of this code in the export, and how many codes the export has.
    pub index: u32,
    pub size: u32,
}

/// Parse a Google Authenticator export code (`otpauth-migration://offline?data=...`).
#[uniffi::export]
pub fn parse_migration(uri: String) -> Result<MigrationBatch, BridgeError> {
    let mut b = otp_from_phone_proto::migration::parse_migration(&uri).map_err(fail)?;
    Ok(MigrationBatch {
        accounts: b.accounts.drain(..).map(Into::into).collect(),
        skipped: std::mem::take(&mut b.skipped),
        index: b.index,
        size: b.size,
    })
}

/// QR codes for exporting accounts to Google Authenticator (or any app that imports its format).
#[derive(Debug, Clone, uniffi::Record)]
pub struct ExportCodes {
    /// One `otpauth-migration://` link per QR code, at most 10 accounts each.
    pub uris: Vec<String>,
    /// "Name: reason" for accounts the format can't carry.
    pub skipped: Vec<String>,
}

#[uniffi::export]
pub fn export_migration(accounts: Vec<OtpAccount>) -> Result<ExportCodes, BridgeError> {
    let mut id = [0u8; 4];
    getrandom::getrandom(&mut id).map_err(fail)?;
    let accounts: Vec<totp::Account> = accounts.into_iter().map(Into::into).collect();
    let (uris, skipped) = otp_from_phone_proto::migration::export(&accounts, u32::from_le_bytes(id) & 0x7fff_ffff);
    Ok(ExportCodes { uris, skipped })
}

/// A QR code as a square of modules (row by row, 1 = dark), without the quiet zone.
#[derive(Debug, Clone, uniffi::Record)]
pub struct QrMatrix {
    pub size: u32,
    pub modules: Vec<u8>,
}

#[uniffi::export]
pub fn qr_matrix(text: String) -> Result<QrMatrix, BridgeError> {
    let code = qrcode::QrCode::new(text.as_bytes()).map_err(fail)?;
    let size = code.width() as u32;
    let modules = code.to_colors().into_iter().map(|c| u8::from(c == qrcode::Color::Dark)).collect();
    Ok(QrMatrix { size, modules })
}

/// The domain accounts are linked to for an origin (`https://accounts.google.com` -> `google.com`).
/// `None` if the origin cannot have codes (not https, an IP address, ...).
#[uniffi::export]
pub fn registrable_domain(origin: String) -> Option<String> {
    totp::registrable_domain(&origin)
}

// ---- backup file -------------------------------------------------------------------------------

#[derive(Debug, Clone, uniffi::Record)]
pub struct BackupEntry {
    pub account: OtpAccount,
    /// Registrable domains the account is linked to.
    pub sites: Vec<String>,
    pub display_name: Option<String>,
}

/// What is wrong with a new passphrase, in words for the user, or null if it will do.
#[uniffi::export]
pub fn passphrase_problem(passphrase: String) -> Option<String> {
    backup::check_passphrase(&passphrase).err().map(|e| e.to_string())
}

/// Why `file` can't be a backup to restore, or null if it looks like one. Needs no passphrase.
#[uniffi::export]
pub fn backup_file_problem(file: Vec<u8>) -> Option<String> {
    backup::check_file(&file).err().map(|e| e.to_string())
}

/// The encrypted backup file. Takes about a second: call it off the main thread.
#[uniffi::export]
pub fn create_backup(entries: Vec<BackupEntry>, passphrase: String) -> Result<Vec<u8>, BridgeError> {
    let entries: Vec<_> = entries
        .into_iter()
        .map(|e| backup::Entry { account: e.account.into(), sites: e.sites, display_name: e.display_name })
        .collect();
    backup::create(&entries, &zeroize::Zeroizing::new(passphrase)).map_err(fail)
}

/// The accounts in a backup file. Takes about a second: call it off the main thread.
#[uniffi::export]
pub fn open_backup(file: Vec<u8>, passphrase: String) -> Result<Vec<BackupEntry>, BridgeError> {
    let entries = backup::open(&file, &zeroize::Zeroizing::new(passphrase)).map_err(fail)?;
    Ok(entries
        .into_iter()
        .map(|e| BackupEntry { account: e.account.into(), sites: e.sites, display_name: e.display_name })
        .collect())
}

/// The registrable domains a service uses ("GitHub" -> `github.com`), its main one first, from the
/// app's own list: safe to link without the user typing them. Empty if the service isn't known.
#[uniffi::export]
pub fn websites_for(issuer: String) -> Vec<String> {
    otp_from_phone_proto::websites::websites_for(&issuer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use otp_from_phone_proto::helper::{HelperEngine, HelperEvent};

    const C: &str = "AA:BB:CC:DD:EE:FF";

    #[test]
    fn bridge_serves_a_full_request() {
        let mut helper =
            HelperEngine::new(dev::helper_keypair(), dev::phone_keypair().public(), "h");
        let phone = Phone::new_with_dev_keys("p".into());
        phone.set_mtu(C.into(), 185);
        helper.set_mtu(185);

        let mut to_helper = Vec::new();
        for p in helper.start().unwrap() {
            to_helper.extend(phone.on_packet(C.into(), p).send);
        }
        let mut to_phone = Vec::new();
        for p in to_helper.drain(..) {
            to_phone.extend(helper.on_packet(&p).send);
        }
        // Helper's hello reaches the phone; the phone's hello reply must reach the helper too,
        // or the transport nonces fall out of step (that is the protocol working as designed).
        let mut hello_reply = Vec::new();
        for p in to_phone {
            hello_reply.extend(phone.on_packet(C.into(), p).send);
        }
        for p in hello_reply {
            helper.on_packet(&p);
        }
        assert!(phone.connected_count() == 1 && helper.is_ready());

        let (_, pk) = helper.request_code("https://example.com", None).unwrap();
        let mut asked = None;
        for p in pk {
            for e in phone.on_packet(C.into(), p).events {
                if let PhoneEvent::ApprovalRequested { id, origin, .. } = e {
                    asked = Some((id, origin));
                }
            }
        }
        let (id, origin) = asked.unwrap();
        assert_eq!(origin, "https://example.com");
        let out = phone.approve(id, "123456".into(), 1, "dev".into(), false).unwrap();
        assert_eq!(out.conn, C);
        let mut got = None;
        for p in out.send {
            for e in helper.on_packet(&p).events {
                if let HelperEvent::Code { code, .. } = e {
                    got = Some(code);
                }
            }
        }
        assert_eq!(got.as_deref(), Some("123456"));
        assert!(phone.approve(id, "x".into(), 1, "y".into(), false).is_err());
        assert_eq!(phone.public_key().len(), 32);
        assert!(generate_private_key().unwrap().len() == 32);
    }

    #[test]
    fn totp_bridge() {
        let a = parse_otpauth("otpauth://totp/GitHub:alice?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8".into()).unwrap();
        assert_eq!((a.issuer.as_str(), a.digits, a.algorithm), ("GitHub", 8, OtpAlgorithm::Sha1));
        assert_eq!(a.secret, b"12345678901234567890");
        let c = totp_code(a.secret, a.algorithm, a.digits, a.period, 59_000).unwrap();
        assert_eq!((c.code.as_str(), c.valid_until_ms), ("94287082", 60_000));
        assert!(parse_otpauth("otpauth://hotp/x?secret=MZXW6".into()).unwrap_err().to_string().contains("time-based"));
        assert_eq!(account_from_key("A".into(), "b".into(), "MZXW6YTBOI".into()).unwrap().secret, b"foobar");
        assert_eq!(registrable_domain("https://accounts.google.com".into()).as_deref(), Some("google.com"));
        assert_eq!(registrable_domain("http://google.com".into()), None);
        let m = parse_migration(
            "otpauth-migration://offline?data=CjEKCkhlbGxvId6tvu8SGEV4YW1wbGU6YWxpY2VAZ29vZ2xlLmNvbRoHRXhhbXBsZTAC".into(),
        )
        .unwrap();
        assert_eq!((m.accounts.len(), m.accounts[0].issuer.as_str(), m.size), (1, "Example", 1));
        assert!(parse_migration("otpauth://totp/x?secret=MZXW6".into()).unwrap_err().to_string().contains("Google Authenticator"));
        let codes = export_migration(m.accounts.clone()).unwrap();
        assert_eq!(codes.uris.len(), 1);
        assert_eq!(parse_migration(codes.uris[0].clone()).unwrap().accounts[0].secret, m.accounts[0].secret);
        let q = qr_matrix(codes.uris[0].clone()).unwrap();
        assert_eq!(q.modules.len(), (q.size * q.size) as usize);
        assert!(q.size >= 21 && q.modules.iter().any(|&m| m == 1));
    }
}

#[cfg(test)]
mod pairing_tests {
    use super::*;
    use otp_from_phone_proto::helper::{HelperEngine, HelperEvent};

    const C: &str = "AA:BB:CC:DD:EE:FF";

    #[test]
    fn bridge_pairs_a_helper() {
        let hk = Keypair::generate().unwrap();
        let phone_priv = generate_private_key().unwrap();
        let phone = Phone::new(phone_priv.clone(), vec![], "p".into()).unwrap();
        let offer = Offer::generate("My laptop").unwrap();
        let uri = offer.to_uri();
        assert_eq!(parse_offer(uri.clone()).unwrap().name, "My laptop");
        assert!(parse_offer("https://x".into()).is_err());
        assert!(phone.begin_pairing("nope".into()).is_err());
        phone.begin_pairing(uri).unwrap();
        assert!(phone.is_pairing());

        let mut helper = HelperEngine::new_pairing(hk.clone(), offer.psk, "h");
        let mut to_phone = helper.start().unwrap();
        let mut paired = None;
        for _ in 0..4 {
            let mut to_helper = vec![];
            for p in to_phone.drain(..) {
                let o = phone.on_packet(C.into(), p);
                to_helper.extend(o.send);
                for e in o.events {
                    if let PhoneEvent::Paired { helper } = e {
                        paired = Some(helper);
                    }
                }
            }
            for p in to_helper {
                let o = helper.on_packet(&p);
                to_phone.extend(o.send);
                assert!(!o.events.iter().any(|e| matches!(e, HelperEvent::ChannelError(_))));
            }
        }
        assert_eq!(paired, Some(hk.public().to_vec()));
        assert!(!phone.is_pairing());
        assert_eq!(public_key_for(phone_priv).unwrap(), phone.public_key());
    }
}
