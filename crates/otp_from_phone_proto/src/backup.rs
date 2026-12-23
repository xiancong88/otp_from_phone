//! The backup file: every account, encrypted with a passphrase only the user knows.
//!
//! ```text
//! magic "OTPPHONE-BACKUP" | version 1 | Argon2id memory KiB, passes, lanes (u32 LE each)
//! | salt (16) | nonce (24) | XChaCha20-Poly1305 ciphertext of the accounts in CBOR
//! ```
//!
//! Everything before the ciphertext is authenticated with it. The file may end up anywhere (a cloud
//! drive, an email), so guessing the passphrase offline has to be slow: that is Argon2id's job, and
//! the reason for [`MIN_PASSPHRASE`]. Pairings are not included: a new phone pairs with its own key.

use crate::totp::{registrable_domain, totp, Account, Algorithm};
use argon2::Argon2;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const MAGIC: &[u8; 16] = b"OTPPHONE-BACKUP\x01";
const SALT: usize = 16;
const NONCE: usize = 24;
const HEADER: usize = MAGIC.len() + 12 + SALT + NONCE;

/// Shortest passphrase accepted, in characters.
pub const MIN_PASSPHRASE: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cost {
    memory_kib: u32,
    passes: u32,
    lanes: u32,
}

/// For new files. Well above OWASP's minimum; around a second on a phone.
const COST: Cost = Cost { memory_kib: 64 * 1024, passes: 3, lanes: 1 };
/// The most a file may ask for, so a made-up one can't exhaust the phone's memory.
const MAX_COST: Cost = Cost { memory_kib: 256 * 1024, passes: 10, lanes: 4 };

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum BackupError {
    #[error("use at least {MIN_PASSPHRASE} characters, for example four or more random words")]
    PassphraseTooShort,
    #[error("that isn't a backup made by this app")]
    NotABackup,
    #[error("this backup was made by a newer version of the app: update it first")]
    TooNew,
    #[error("wrong passphrase, or the file is damaged")]
    WrongPassphrase,
    #[error("the backup can't be read")]
    Unreadable,
    #[error("not enough memory, or no randomness, to do this")]
    System,
}

/// One account as it is backed up.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    pub account: Account,
    /// Registrable domains it is linked to.
    pub sites: Vec<String>,
    /// The name the user gave it.
    pub display_name: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Contents {
    accounts: Vec<Stored>,
}

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct Stored {
    issuer: String,
    account: String,
    #[serde(with = "serde_bytes")]
    secret: Vec<u8>,
    algorithm: String,
    digits: u32,
    period: u32,
    #[serde(default)]
    sites: Vec<String>,
    #[serde(default)]
    name: Option<String>,
}

/// The same characters typed on another keyboard may be encoded differently ("é" as one or two).
fn normalized(passphrase: &str) -> Zeroizing<String> {
    Zeroizing::new(passphrase.nfkc().collect())
}

pub fn check_passphrase(passphrase: &str) -> Result<(), BackupError> {
    let long_enough = normalized(passphrase).trim().chars().count() >= MIN_PASSPHRASE;
    long_enough.then_some(()).ok_or(BackupError::PassphraseTooShort)
}

fn cipher(passphrase: &str, salt: &[u8], cost: Cost) -> Result<XChaCha20Poly1305, BackupError> {
    let params = argon2::Params::new(cost.memory_kib, cost.passes, cost.lanes, Some(32)).map_err(|_| BackupError::Unreadable)?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
        .hash_password_into(normalized(passphrase).as_bytes(), salt, &mut *key)
        .map_err(|_| BackupError::System)?;
    Ok(XChaCha20Poly1305::new((&*key).into()))
}

/// The file for `entries`. Slow on purpose: not for a UI thread.
pub fn create(entries: &[Entry], passphrase: &str) -> Result<Vec<u8>, BackupError> {
    check_passphrase(passphrase)?;
    create_with(entries, passphrase, COST)
}

fn create_with(entries: &[Entry], passphrase: &str, cost: Cost) -> Result<Vec<u8>, BackupError> {
    let accounts = entries.iter().map(|e| Stored {
        issuer: e.account.issuer.clone(),
        account: e.account.account.clone(),
        secret: e.account.secret.clone(),
        algorithm: match e.account.algorithm {
            Algorithm::Sha1 => "SHA1",
            Algorithm::Sha256 => "SHA256",
            Algorithm::Sha512 => "SHA512",
        }
        .into(),
        digits: e.account.digits,
        period: e.account.period,
        sites: e.sites.clone(),
        name: e.display_name.clone(),
    });
    let mut plain = Zeroizing::new(Vec::new());
    ciborium::into_writer(&Contents { accounts: accounts.collect() }, &mut *plain).map_err(|_| BackupError::System)?;

    let mut random = [0u8; SALT + NONCE];
    getrandom::getrandom(&mut random).map_err(|_| BackupError::System)?;
    let mut file = MAGIC.to_vec();
    for n in [cost.memory_kib, cost.passes, cost.lanes] {
        file.extend(n.to_le_bytes());
    }
    file.extend(random);
    let (salt, nonce) = random.split_at(SALT);
    let sealed = cipher(passphrase, salt, cost)?
        .encrypt(XNonce::from_slice(nonce), Payload { msg: &plain, aad: &file })
        .map_err(|_| BackupError::System)?;
    file.extend(sealed);
    Ok(file)
}

/// Whether `file` looks like a backup this version can open. Quick, and needs no passphrase.
pub fn check_file(file: &[u8]) -> Result<(), BackupError> {
    let name = MAGIC.len() - 1;
    if file.len() <= name || file[..name] != MAGIC[..name] {
        return Err(BackupError::NotABackup);
    }
    if file[name] > MAGIC[name] {
        return Err(BackupError::TooNew);
    }
    if file.len() < HEADER || file[name] != MAGIC[name] {
        return Err(BackupError::Unreadable);
    }
    Ok(())
}

/// The accounts in `file`. Slow on purpose: not for a UI thread.
pub fn open(file: &[u8], passphrase: &str) -> Result<Vec<Entry>, BackupError> {
    check_file(file)?;
    let (header, sealed) = file.split_at(HEADER);
    let number = |i: usize| {
        let at = MAGIC.len() + 4 * i;
        u32::from_le_bytes(header[at..at + 4].try_into().expect("four bytes"))
    };
    let cost = Cost { memory_kib: number(0), passes: number(1), lanes: number(2) };
    if cost.memory_kib > MAX_COST.memory_kib || cost.passes > MAX_COST.passes || cost.lanes > MAX_COST.lanes {
        return Err(BackupError::Unreadable);
    }
    let (salt, nonce) = header[MAGIC.len() + 12..].split_at(SALT);
    let plain = cipher(passphrase, salt, cost)?
        .decrypt(XNonce::from_slice(nonce), Payload { msg: sealed, aad: header })
        .map(Zeroizing::new)
        .map_err(|_| BackupError::WrongPassphrase)?;
    let contents: Contents = ciborium::from_reader(&plain[..]).map_err(|_| BackupError::Unreadable)?;
    contents.accounts.iter().map(entry).collect()
}

fn entry(s: &Stored) -> Result<Entry, BackupError> {
    let algorithm = match s.algorithm.as_str() {
        "SHA1" => Algorithm::Sha1,
        "SHA256" => Algorithm::Sha256,
        "SHA512" => Algorithm::Sha512,
        _ => return Err(BackupError::Unreadable),
    };
    // Only what can make codes.
    totp(&s.secret, algorithm, s.digits, s.period, 0).map_err(|_| BackupError::Unreadable)?;
    Ok(Entry {
        account: Account {
            issuer: s.issuer.clone(),
            account: s.account.clone(),
            secret: s.secret.clone(),
            algorithm,
            digits: s.digits,
            period: s.period,
        },
        sites: s.sites.iter().filter(|d| registrable_domain(&format!("https://{d}")).as_ref() == Some(d)).cloned().collect(),
        display_name: s.name.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &str = "correct horse battery staple";
    /// Cheap, so the tests that need many files are quick.
    const FAST: Cost = Cost { memory_kib: 64, passes: 1, lanes: 1 };

    fn entries() -> Vec<Entry> {
        let account = |issuer: &str, secret: &[u8], algorithm, digits, period| Account {
            issuer: issuer.into(), account: "alice@example.com".into(), secret: secret.to_vec(), algorithm, digits, period,
        };
        vec![
            Entry { account: account("GitHub", b"12345678901234567890", Algorithm::Sha1, 6, 30), sites: vec!["github.com".into()], display_name: Some("Work ✓".into()) },
            // What the QR code export can't carry: 60 seconds, 7 digits, a long key.
            Entry { account: account("Bank", &[0xA5; 300], Algorithm::Sha512, 7, 60), sites: vec![], display_name: None },
        ]
    }

    #[test]
    fn everything_comes_back() {
        let file = create(&entries(), PASS).unwrap();
        assert_eq!(open(&file, PASS).unwrap(), entries());
        assert_eq!(open(&file, "correct horse battery stapl"), Err(BackupError::WrongPassphrase));
        assert_eq!(open(&create(&[], PASS).unwrap(), PASS).unwrap(), []);
    }

    #[test]
    fn nothing_readable_in_the_file_and_no_two_alike() {
        let (a, b) = (create_with(&entries(), PASS, FAST).unwrap(), create_with(&entries(), PASS, FAST).unwrap());
        for needle in [&b"12345678901234567890"[..], b"GitHub", b"alice", b"github.com"] {
            assert!(!a.windows(needle.len()).any(|w| w == needle));
        }
        assert_ne!(a[HEADER - SALT - NONCE..], b[HEADER - SALT - NONCE..]);
    }

    #[test]
    fn any_change_or_cut_is_noticed() {
        let file = create_with(&entries(), PASS, FAST).unwrap();
        for i in (0..file.len()).filter(|i| !(MAGIC.len()..MAGIC.len() + 12).contains(i)) {
            let mut bad = file.clone();
            bad[i] ^= 1;
            assert!(open(&bad, PASS).is_err(), "byte {i}");
        }
        let mut cheaper = file.clone();
        cheaper[MAGIC.len()] = 32;
        assert_eq!(open(&cheaper, PASS), Err(BackupError::WrongPassphrase), "the cost is authenticated");
        for n in 0..file.len() {
            assert!(open(&file[..n], PASS).is_err(), "first {n} bytes");
        }
    }

    #[test]
    fn other_files_are_refused_before_any_work() {
        assert_eq!(open(b"", PASS), Err(BackupError::NotABackup));
        assert_eq!(open(b"%PDF-1.7 something else entirely", PASS), Err(BackupError::NotABackup));
        let mut file = create_with(&entries(), PASS, FAST).unwrap();
        file[MAGIC.len()..MAGIC.len() + 4].copy_from_slice(&u32::MAX.to_le_bytes()); // 4 TB of memory
        assert_eq!(open(&file, PASS), Err(BackupError::Unreadable));
        file[MAGIC.len() - 1] = 2;
        assert_eq!(open(&file, PASS), Err(BackupError::TooNew));
    }

    #[test]
    fn passphrases() {
        assert_eq!(create(&entries(), "elevenchars"), Err(BackupError::PassphraseTooShort));
        assert_eq!(check_passphrase("            "), Err(BackupError::PassphraseTooShort));
        assert_eq!(check_passphrase("twelve chars"), Ok(()));
        // "é" as one character, and as "e" plus an accent.
        let file = create_with(&entries(), "caf\u{e9} caf\u{e9} caf\u{e9}", FAST).unwrap();
        assert!(open(&file, "cafe\u{301} cafe\u{301} cafe\u{301}").is_ok());
    }

    /// A file made by version 1 must open for ever. If this fails, the format changed: add a version.
    #[test]
    fn a_file_from_the_first_version_opens() {
        let file: Vec<u8> = include_str!("backup_v1.hex").split_whitespace().collect::<String>().as_bytes()
            .chunks(2).map(|h| u8::from_str_radix(std::str::from_utf8(h).unwrap(), 16).unwrap()).collect();
        assert_eq!(open(&file, PASS).unwrap(), entries());
    }
}
