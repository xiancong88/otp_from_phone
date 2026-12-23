//! Google Authenticator's "Transfer accounts" export: `otpauth-migration://offline?data=<base64>`,
//! where `data` is a protobuf `MigrationPayload` holding up to ~10 accounts per QR code. Both
//! directions: [`parse_migration`] (import) and [`export`] (codes Google Authenticator can scan).
//!
//! The schema is small and fixed, so it is decoded by hand (no protobuf dependency):
//!
//! ```text
//! MigrationPayload { repeated OtpParameters otp_parameters = 1; int32 version = 2;
//!                    int32 batch_size = 3; int32 batch_index = 4; int32 batch_id = 5; }
//! OtpParameters    { bytes secret = 1; string name = 2; string issuer = 3;
//!                    Algorithm algorithm = 4;   // 0 unspecified, 1 SHA1, 2 SHA256, 3 SHA512, 4 MD5
//!                    DigitCount digits = 5;     // 0 unspecified, 1 six, 2 eight
//!                    OtpType type = 6;          // 0 unspecified, 1 HOTP, 2 TOTP
//!                    int64 counter = 7; }
//! ```

use crate::totp::{Account, Algorithm};
use base64::Engine as _;

/// One QR code's worth of accounts.
#[derive(Debug)]
pub struct Batch {
    pub accounts: Vec<Account>,
    /// Entries that cannot be imported, as "name: reason" for the user.
    pub skipped: Vec<String>,
    /// 0-based position of this QR code in the export, and how many codes the export has.
    pub index: u32,
    pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MigrationError {
    #[error("not a Google Authenticator export code")]
    NotMigration,
    #[error("the export code is damaged or incomplete")]
    Corrupt,
}

/// A minimal protobuf reader: varints and length-delimited fields; other wire types are skipped.
struct Reader<'a> {
    buf: &'a [u8],
}

enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Other,
}

impl<'a> Reader<'a> {
    fn varint(&mut self) -> Result<u64, MigrationError> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let (&b, rest) = self.buf.split_first().ok_or(MigrationError::Corrupt)?;
            self.buf = rest;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(MigrationError::Corrupt)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], MigrationError> {
        if n > self.buf.len() {
            return Err(MigrationError::Corrupt);
        }
        let (head, rest) = self.buf.split_at(n);
        self.buf = rest;
        Ok(head)
    }

    /// The next (field number, value), or `None` at the end.
    fn next(&mut self) -> Result<Option<(u64, Field<'a>)>, MigrationError> {
        if self.buf.is_empty() {
            return Ok(None);
        }
        let key = self.varint()?;
        let field = match key & 7 {
            0 => Field::Varint(self.varint()?),
            2 => {
                let n = usize::try_from(self.varint()?).map_err(|_| MigrationError::Corrupt)?;
                Field::Bytes(self.take(n)?)
            }
            1 => {
                self.take(8)?;
                Field::Other
            }
            5 => {
                self.take(4)?;
                Field::Other
            }
            _ => return Err(MigrationError::Corrupt),
        };
        Ok(Some((key >> 3, field)))
    }
}

fn percent_decode(s: &str) -> Result<String, MigrationError> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).ok_or(MigrationError::Corrupt)?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| MigrationError::Corrupt)?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| MigrationError::Corrupt)
}

fn decode_base64(s: &str) -> Result<Vec<u8>, MigrationError> {
    // Standard alphabet with padding is what Google Authenticator emits; be lenient about the rest.
    let s = s.trim().replace(' ', "+");
    let unpadded = s.trim_end_matches('=');
    let cfg = base64::engine::GeneralPurposeConfig::new()
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent);
    base64::engine::GeneralPurpose::new(&base64::alphabet::STANDARD, cfg)
        .decode(unpadded)
        .or_else(|_| base64::engine::GeneralPurpose::new(&base64::alphabet::URL_SAFE, cfg).decode(unpadded))
        .map_err(|_| MigrationError::Corrupt)
}

/// Turn one `OtpParameters` message into an account, or a reason it can't be imported.
fn parse_entry(msg: &[u8]) -> Result<Result<Account, String>, MigrationError> {
    let (mut secret, mut name, mut issuer) = (Vec::new(), String::new(), String::new());
    let (mut algorithm, mut digits, mut kind) = (0u64, 0u64, 0u64);
    let mut r = Reader { buf: msg };
    while let Some((n, f)) = r.next()? {
        match (n, f) {
            (1, Field::Bytes(b)) => secret = b.to_vec(),
            (2, Field::Bytes(b)) => name = String::from_utf8_lossy(b).trim().to_string(),
            (3, Field::Bytes(b)) => issuer = String::from_utf8_lossy(b).trim().to_string(),
            (4, Field::Varint(v)) => algorithm = v,
            (5, Field::Varint(v)) => digits = v,
            (6, Field::Varint(v)) => kind = v,
            _ => {}
        }
    }
    // Google Authenticator often stores "Issuer:account" in `name`, like the otpauth label.
    let account = match name.split_once(':') {
        Some((prefix, rest)) if issuer.is_empty() || prefix.trim().eq_ignore_ascii_case(&issuer) => {
            if issuer.is_empty() {
                issuer = prefix.trim().to_string();
            }
            rest.trim().to_string()
        }
        _ => name,
    };
    let who = crate::totp::label(&issuer, &account);
    let skip = |why: &str| Ok(Err(format!("{who}: {why}")));
    if kind == 1 {
        return skip("counter-based (HOTP) codes aren't supported");
    }
    let algorithm = match algorithm {
        0 | 1 => Algorithm::Sha1,
        2 => Algorithm::Sha256,
        3 => Algorithm::Sha512,
        _ => return skip("uses MD5, which isn't supported"),
    };
    let digits = match digits {
        0 | 1 => 6,
        2 => 8,
        _ => return skip("unknown code length"),
    };
    if secret.is_empty() {
        return skip("no secret key");
    }
    Ok(Ok(Account { issuer, account, secret, algorithm, digits, period: 30 }))
}

/// Parse one Google Authenticator export QR code.
pub fn parse_migration(uri: &str) -> Result<Batch, MigrationError> {
    let uri = uri.trim();
    const PREFIX: &str = "otpauth-migration://";
    if uri.len() < PREFIX.len() || !uri[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        return Err(MigrationError::NotMigration);
    }
    let query = uri.split_once('?').map(|(_, q)| q).ok_or(MigrationError::Corrupt)?;
    let data = query
        .split('&')
        .find_map(|p| p.strip_prefix("data="))
        .ok_or(MigrationError::Corrupt)?;
    let mut payload = decode_base64(&percent_decode(data)?)?;

    let mut batch = Batch { accounts: Vec::new(), skipped: Vec::new(), index: 0, size: 1 };
    let result = (|| {
        let mut r = Reader { buf: &payload };
        while let Some((n, f)) = r.next()? {
            match (n, f) {
                (1, Field::Bytes(entry)) => match parse_entry(entry)? {
                    Ok(a) => batch.accounts.push(a),
                    Err(why) => batch.skipped.push(why),
                },
                (3, Field::Varint(v)) => batch.size = (v as u32).max(1),
                (4, Field::Varint(v)) => batch.index = v as u32,
                _ => {}
            }
        }
        Ok(())
    })();
    zeroize::Zeroize::zeroize(&mut payload);
    result.map(|()| batch)
}

// ---- export -------------------------------------------------------------------------------------

/// Accounts per QR code, as Google Authenticator does (keeps each code easy to scan).
pub const EXPORT_BATCH: usize = 10;

fn put_varint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn put_bytes(field: u64, b: &[u8], out: &mut Vec<u8>) {
    put_varint(field << 3 | 2, out);
    put_varint(b.len() as u64, out);
    out.extend_from_slice(b);
}

fn put_int(field: u64, v: u64, out: &mut Vec<u8>) {
    put_varint(field << 3, out);
    put_varint(v, out);
}

/// The export QR codes (as `otpauth-migration://` links) for `accounts`, and "name: reason" for
/// accounts the format can't carry (it has no period field, and only 6 or 8 digits).
/// `batch_id` ties the codes of one export together.
pub fn export(accounts: &[Account], batch_id: u32) -> (Vec<String>, Vec<String>) {
    let mut skipped = Vec::new();
    let usable: Vec<&Account> = accounts
        .iter()
        .filter(|a| {
            let who = crate::totp::label(&a.issuer, &a.account);
            let why = if a.period != 30 {
                Some(format!("{who}: uses {}-second codes; Google Authenticator only supports 30", a.period))
            } else if a.digits != 6 && a.digits != 8 {
                Some(format!("{who}: {}-digit codes can't be exported", a.digits))
            } else if a.secret.is_empty() {
                Some(format!("{who}: no secret key"))
            } else {
                None
            };
            why.map(|w| skipped.push(w)).is_none()
        })
        .collect();

    let size = usable.len().div_ceil(EXPORT_BATCH).max(1) as u64;
    let uris = usable
        .chunks(EXPORT_BATCH)
        .enumerate()
        .map(|(i, chunk)| {
            let mut p = Vec::new();
            for a in chunk {
                let mut e = Vec::new();
                put_bytes(1, &a.secret, &mut e);
                // Google Authenticator's own exports put "Issuer:account" in `name`.
                let name = if a.issuer.is_empty() { a.account.clone() } else { format!("{}:{}", a.issuer, a.account) };
                put_bytes(2, name.as_bytes(), &mut e);
                put_bytes(3, a.issuer.as_bytes(), &mut e);
                let alg = match a.algorithm {
                    Algorithm::Sha1 => 1,
                    Algorithm::Sha256 => 2,
                    Algorithm::Sha512 => 3,
                };
                put_int(4, alg, &mut e);
                put_int(5, if a.digits == 8 { 2 } else { 1 }, &mut e);
                put_int(6, 2, &mut e); // TOTP
                put_bytes(1, &e, &mut p);
                zeroize::Zeroize::zeroize(&mut e);
            }
            put_int(2, 1, &mut p); // version
            put_int(3, size, &mut p);
            put_int(4, i as u64, &mut p);
            put_int(5, u64::from(batch_id), &mut p);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&p);
            zeroize::Zeroize::zeroize(&mut p);
            let data: String = b64
                .chars()
                .map(|c| match c {
                    '+' => "%2B".to_string(),
                    '/' => "%2F".to_string(),
                    '=' => "%3D".to_string(),
                    c => c.to_string(),
                })
                .collect();
            format!("otpauth-migration://offline?data={data}")
        })
        .collect();
    (uris, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Minimal protobuf writer, to build payloads for the tests.
    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return;
            }
            out.push(b | 0x80);
        }
    }
    fn bytes(field: u64, b: &[u8], out: &mut Vec<u8>) {
        varint(field << 3 | 2, out);
        varint(b.len() as u64, out);
        out.extend_from_slice(b);
    }
    fn int(field: u64, v: u64, out: &mut Vec<u8>) {
        varint(field << 3, out);
        varint(v, out);
    }
    fn entry(secret: &[u8], name: &str, issuer: &str, alg: u64, digits: u64, kind: u64) -> Vec<u8> {
        let mut e = Vec::new();
        bytes(1, secret, &mut e);
        bytes(2, name.as_bytes(), &mut e);
        bytes(3, issuer.as_bytes(), &mut e);
        int(4, alg, &mut e);
        int(5, digits, &mut e);
        int(6, kind, &mut e);
        e
    }
    fn uri(payload: &[u8]) -> String {
        let b64 = base64::engine::general_purpose::STANDARD.encode(payload);
        let enc: String = b64.chars().map(|c| match c { '+' => "%2B".into(), '/' => "%2F".into(), '=' => "%3D".into(), c => c.to_string() }).collect();
        format!("otpauth-migration://offline?data={enc}")
    }

    #[test]
    fn decodes_the_published_example() {
        // The Key URI format's example account (Example:alice@google.com, JBSWY3DPEHPK3PXP) as a
        // Google Authenticator export, as circulated in migration-decoder projects.
        let b = parse_migration(
            "otpauth-migration://offline?data=CjEKCkhlbGxvId6tvu8SGEV4YW1wbGU6YWxpY2VAZ29vZ2xlLmNvbRoHRXhhbXBsZTAC",
        )
        .unwrap();
        assert_eq!(b.accounts.len(), 1);
        let a = &b.accounts[0];
        assert_eq!((a.issuer.as_str(), a.account.as_str()), ("Example", "alice@google.com"));
        assert_eq!(a.secret, b"Hello!\xde\xad\xbe\xef");
        assert_eq!((a.algorithm, a.digits, a.period), (Algorithm::Sha1, 6, 30));
        assert_eq!((b.index, b.size), (0, 1));
    }

    #[test]
    fn decodes_a_mixed_batch_and_explains_what_it_skips() {
        let mut p = Vec::new();
        bytes(1, &entry(b"12345678901234567890", "alice@example.com", "GitHub", 1, 1, 2), &mut p);
        bytes(1, &entry(b"abcdefghij", "Work:bob", "", 2, 2, 2), &mut p);
        bytes(1, &entry(b"zzzzzzzzzz", "counter", "Bank", 1, 1, 1), &mut p);
        bytes(1, &entry(b"yyyyyyyyyy", "old", "Legacy", 4, 1, 2), &mut p);
        int(2, 1, &mut p);
        int(3, 2, &mut p);
        int(4, 1, &mut p);
        int(5, 12345, &mut p);
        let b = parse_migration(&uri(&p)).unwrap();
        assert_eq!((b.index, b.size), (1, 2));
        assert_eq!(b.accounts.len(), 2);
        assert_eq!((b.accounts[0].issuer.as_str(), b.accounts[0].account.as_str()), ("GitHub", "alice@example.com"));
        assert_eq!((b.accounts[1].issuer.as_str(), b.accounts[1].account.as_str()), ("Work", "bob"));
        assert_eq!((b.accounts[1].algorithm, b.accounts[1].digits), (Algorithm::Sha256, 8));
        assert_eq!(b.skipped.len(), 2);
        assert!(b.skipped[0].starts_with("Bank (counter)") && b.skipped[0].contains("HOTP"));
        assert!(b.skipped[1].contains("MD5"));
        // The decoded secret really works as a TOTP key (RFC 6238 vector, SHA-1, 6 digits).
        let (code, _) = crate::totp::totp(&b.accounts[0].secret, Algorithm::Sha1, 6, 30, 59_000).unwrap();
        assert_eq!(code, "287082");
    }

    fn acct(issuer: &str, account: &str, secret: &[u8], digits: u32, period: u32) -> Account {
        Account { issuer: issuer.into(), account: account.into(), secret: secret.to_vec(), algorithm: Algorithm::Sha1, digits, period }
    }

    #[test]
    fn export_round_trips_through_import() {
        let mut a = acct("GitHub", "alice@example.com", b"12345678901234567890", 6, 30);
        a.algorithm = Algorithm::Sha256;
        let b = acct("", "bob", b"abcdefghij", 8, 30);
        let (uris, skipped) = export(&[a.clone(), b.clone()], 7);
        assert!(skipped.is_empty());
        assert_eq!(uris.len(), 1);
        let back = parse_migration(&uris[0]).unwrap();
        assert_eq!((back.index, back.size), (0, 1));
        assert_eq!(back.accounts, vec![a, b]);
    }

    #[test]
    fn export_matches_google_authenticators_own_encoding() {
        // Re-encoding the published example gives the same entry bytes Google Authenticator wrote.
        let a = acct("Example", "alice@google.com", b"Hello!\xde\xad\xbe\xef", 6, 30);
        let (uris, _) = export(&[a], 0);
        let ours = decode_base64(&percent_decode(uris[0].split_once("data=").unwrap().1).unwrap()).unwrap();
        let theirs = decode_base64("CjEKCkhlbGxvId6tvu8SGEV4YW1wbGU6YWxpY2VAZ29vZ2xlLmNvbRoHRXhhbXBsZTAC").unwrap();
        // Theirs omits algorithm/digits (defaults) and the batch fields; compare the shared fields.
        let fields = |buf: &[u8]| {
            let mut r = Reader { buf };
            let Some((1, Field::Bytes(entry))) = r.next().unwrap() else { panic!() };
            let mut out = Vec::new();
            let mut e = Reader { buf: entry };
            while let Some((n, f)) = e.next().unwrap() {
                if let Field::Bytes(b) = f {
                    out.push((n, b.to_vec()));
                }
            }
            out
        };
        assert_eq!(fields(&ours), fields(&theirs));
    }

    #[test]
    fn export_batches_by_ten_and_skips_what_the_format_cannot_hold() {
        let many: Vec<Account> = (0..23).map(|i| acct("Site", &format!("user{i}"), b"0123456789", 6, 30)).collect();
        let mut with_odd = many.clone();
        with_odd.push(acct("Steam", "x", b"0123456789", 5, 30));
        with_odd.push(acct("Odd", "y", b"0123456789", 6, 60));
        let (uris, skipped) = export(&with_odd, 99);
        assert_eq!(uris.len(), 3);
        assert_eq!(skipped.len(), 2);
        assert!(skipped[0].starts_with("Steam (x)") && skipped[1].contains("60-second"));
        let parts: Vec<Batch> = uris.iter().map(|u| parse_migration(u).unwrap()).collect();
        assert_eq!(parts.iter().map(|b| (b.index, b.size, b.accounts.len())).collect::<Vec<_>>(), vec![(0, 3, 10), (1, 3, 10), (2, 3, 3)]);
        let all: Vec<Account> = parts.into_iter().flat_map(|b| b.accounts).collect();
        assert_eq!(all, many);
    }

    #[test]
    fn rejects_other_codes_and_damaged_data() {
        assert_eq!(parse_migration("otpauth://totp/x?secret=MZXW6").unwrap_err(), MigrationError::NotMigration);
        assert_eq!(parse_migration("otpauth-migration://offline").unwrap_err(), MigrationError::Corrupt);
        assert_eq!(parse_migration("otpauth-migration://offline?data=%%%").unwrap_err(), MigrationError::Corrupt);
        // A length that runs past the end.
        assert_eq!(parse_migration(&uri(&[0x0a, 0x50, 0x01])).unwrap_err(), MigrationError::Corrupt);
        // Unpadded and unencoded base64 is accepted too.
        let ok = "otpauth-migration://offline?data=CjEKCkhlbGxvId6tvu8SGEV4YW1wbGU6YWxpY2VAZ29vZ2xlLmNvbRoHRXhhbXBsZTAC";
        assert_eq!(parse_migration(ok).unwrap().accounts.len(), 1);
    }
}
