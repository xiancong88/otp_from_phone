//! Phone side of PROTOCOL.md section 7: TOTP codes (RFC 6238), `otpauth://` account links, and the
//! registrable domain an origin is matched on.
//!
//! The phone stores accounts and their site bindings; this module holds the parts that must be
//! exactly right and are easy to test: decoding, code generation, and domain extraction.

use hmac::{Hmac, Mac};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    Sha1,
    Sha256,
    Sha512,
}

/// An account as an `otpauth://totp/...` link describes it.
#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    pub issuer: String,
    pub account: String,
    pub secret: Vec<u8>,
    pub algorithm: Algorithm,
    pub digits: u32,
    pub period: u32,
}

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account")
            .field("issuer", &self.issuer)
            .field("account", &self.account)
            .field("secret", &"<redacted>")
            .field("algorithm", &self.algorithm)
            .field("digits", &self.digits)
            .field("period", &self.period)
            .finish()
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.secret);
    }
}

/// How an account is shown: "Issuer (account)", or whichever part exists.
pub fn label(issuer: &str, account: &str) -> String {
    match (issuer.is_empty(), account.is_empty()) {
        (false, false) => format!("{issuer} ({account})"),
        (false, true) => issuer.to_string(),
        (true, false) => account.to_string(),
        (true, true) => "Unnamed account".to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OtpError {
    #[error("not an authenticator QR code (expected an otpauth:// link)")]
    NotOtpauth,
    #[error("this is a counter-based (HOTP) code; only time-based codes are supported")]
    Hotp,
    #[error("the link has no secret key")]
    NoSecret,
    #[error("the secret key is not valid (expected letters A-Z and digits 2-7)")]
    BadSecret,
    #[error("unsupported algorithm {0:?}")]
    Algorithm(String),
    #[error("codes must have 6 to 8 digits")]
    Digits,
    #[error("the code period must be 1 to 300 seconds")]
    Period,
    #[error("the link is badly encoded")]
    Encoding,
}

/// RFC 4648 base32, as authenticator setup keys are written: case-insensitive, spaces, dashes and
/// padding ignored.
pub fn base32_decode(s: &str) -> Result<Vec<u8>, OtpError> {
    let mut out = Vec::with_capacity(s.len() * 5 / 8);
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.chars().filter(|c| !matches!(c, ' ' | '-' | '=')) {
        let v = match c.to_ascii_uppercase() {
            c @ 'A'..='Z' => c as u32 - 'A' as u32,
            c @ '2'..='7' => c as u32 - '2' as u32 + 26,
            _ => return Err(OtpError::BadSecret),
        };
        buf = (buf << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    if out.is_empty() {
        return Err(OtpError::BadSecret);
    }
    Ok(out)
}

fn percent_decode(s: &str, plus_is_space: bool) -> Result<String, OtpError> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = b.get(i + 1..i + 3).ok_or(OtpError::Encoding)?;
                let hex = std::str::from_utf8(hex).map_err(|_| OtpError::Encoding)?;
                out.push(u8::from_str_radix(hex, 16).map_err(|_| OtpError::Encoding)?);
                i += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| OtpError::Encoding)
}

fn check(digits: u32, period: u32) -> Result<(), OtpError> {
    if !(6..=8).contains(&digits) {
        return Err(OtpError::Digits);
    }
    if !(1..=300).contains(&period) {
        return Err(OtpError::Period);
    }
    Ok(())
}

/// Parse `otpauth://totp/Issuer:account?secret=...&issuer=...&algorithm=...&digits=...&period=...`
/// (the "Key URI format" every authenticator app reads).
pub fn parse_otpauth(uri: &str) -> Result<Account, OtpError> {
    let uri = uri.trim();
    let rest = uri
        .get(..10)
        .filter(|p| p.eq_ignore_ascii_case("otpauth://"))
        .map(|_| &uri[10..])
        .ok_or(OtpError::NotOtpauth)?;
    let (kind, rest) = rest.split_once('/').ok_or(OtpError::NotOtpauth)?;
    match kind.to_ascii_lowercase().as_str() {
        "totp" => {}
        "hotp" => return Err(OtpError::Hotp),
        _ => return Err(OtpError::NotOtpauth),
    }
    let (label, query) = rest.split_once('?').unwrap_or((rest, ""));
    let label = percent_decode(label, false)?;
    let (mut issuer, account) = match label.split_once(':') {
        Some((i, a)) => (i.trim().to_string(), a.trim().to_string()),
        None => (String::new(), label.trim().to_string()),
    };

    let (mut secret, mut algorithm, mut digits, mut period) = (None, Algorithm::Sha1, 6, 30);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = percent_decode(v, true)?;
        match k.to_ascii_lowercase().as_str() {
            "secret" => secret = Some(base32_decode(&v)?),
            // The parameter wins over the label prefix (Key URI format).
            "issuer" if !v.trim().is_empty() => issuer = v.trim().to_string(),
            "algorithm" => {
                algorithm = match v.to_ascii_uppercase().as_str() {
                    "SHA1" => Algorithm::Sha1,
                    "SHA256" => Algorithm::Sha256,
                    "SHA512" => Algorithm::Sha512,
                    _ => return Err(OtpError::Algorithm(v)),
                }
            }
            "digits" => digits = v.parse().map_err(|_| OtpError::Digits)?,
            "period" => period = v.parse().map_err(|_| OtpError::Period)?,
            _ => {} // unknown parameters (image, color, ...) are ignored
        }
    }
    check(digits, period)?;
    let secret = secret.ok_or(OtpError::NoSecret)?;
    Ok(Account { issuer, account, secret, algorithm, digits, period })
}

/// An account typed in by hand from a site's "can't scan? enter this key" text. Uses the defaults
/// nearly every site uses: SHA-1, 6 digits, 30 seconds.
pub fn account_from_key(issuer: &str, account: &str, key: &str) -> Result<Account, OtpError> {
    Ok(Account {
        issuer: issuer.trim().to_string(),
        account: account.trim().to_string(),
        secret: base32_decode(key)?,
        algorithm: Algorithm::Sha1,
        digits: 6,
        period: 30,
    })
}

fn hmac<M: Mac + hmac::digest::KeyInit>(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut m = <M as hmac::digest::KeyInit>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(msg);
    m.finalize().into_bytes().to_vec()
}

/// RFC 4226 HOTP value for `counter`.
fn hotp(secret: &[u8], algorithm: Algorithm, digits: u32, counter: u64) -> String {
    let msg = counter.to_be_bytes();
    let mut h = match algorithm {
        Algorithm::Sha1 => hmac::<Hmac<sha1::Sha1>>(secret, &msg),
        Algorithm::Sha256 => hmac::<Hmac<sha2::Sha256>>(secret, &msg),
        Algorithm::Sha512 => hmac::<Hmac<sha2::Sha512>>(secret, &msg),
    };
    let off = (h[h.len() - 1] & 0x0f) as usize;
    let bin = u32::from_be_bytes([h[off] & 0x7f, h[off + 1], h[off + 2], h[off + 3]]);
    zeroize::Zeroize::zeroize(&mut h);
    format!("{:0width$}", bin % 10u32.pow(digits), width = digits as usize)
}

/// The code for the period containing `unix_ms`, and when that period ends (unix ms).
pub fn totp(secret: &[u8], algorithm: Algorithm, digits: u32, period: u32, unix_ms: u64) -> Result<(String, u64), OtpError> {
    check(digits, period)?;
    if secret.is_empty() {
        return Err(OtpError::NoSecret);
    }
    let counter = unix_ms / 1000 / period as u64;
    let valid_until_ms = (counter + 1) * period as u64 * 1000;
    Ok((hotp(secret, algorithm, digits, counter), valid_until_ms))
}

/// The registrable domain (eTLD+1, Public Suffix List) of an `https://` origin, which is what
/// accounts are bound to. `None` for anything else, including IP addresses and bare suffixes.
pub fn registrable_domain(origin: &str) -> Option<String> {
    let rest = origin.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if host.starts_with('[') {
        return None; // IPv6 literal
    }
    let host = host.split(':').next()?.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.parse::<std::net::Ipv4Addr>().is_ok() {
        return None;
    }
    let domain = psl::domain_str(&host)?;
    Some(domain.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_vectors() {
        // RFC 6238 appendix B: the seeds are ASCII digits repeated to the hash's block size.
        let sha1 = b"12345678901234567890".to_vec();
        let sha256 = b"12345678901234567890123456789012".to_vec();
        let sha512 = b"1234567890123456789012345678901234567890123456789012345678901234".to_vec();
        let cases: [(u64, &str, &str, &str); 6] = [
            (59, "94287082", "46119246", "90693936"),
            (1111111109, "07081804", "68084774", "25091201"),
            (1111111111, "14050471", "67062674", "99943326"),
            (1234567890, "89005924", "91819424", "93441116"),
            (2000000000, "69279037", "90698825", "38618901"),
            (20000000000, "65353130", "77737706", "47863826"),
        ];
        for (t, c1, c256, c512) in cases {
            let ms = t * 1000;
            assert_eq!(totp(&sha1, Algorithm::Sha1, 8, 30, ms).unwrap().0, c1, "sha1 t={t}");
            assert_eq!(totp(&sha256, Algorithm::Sha256, 8, 30, ms).unwrap().0, c256, "sha256 t={t}");
            assert_eq!(totp(&sha512, Algorithm::Sha512, 8, 30, ms).unwrap().0, c512, "sha512 t={t}");
        }
    }

    #[test]
    fn six_digits_keep_leading_zeros_and_validity_is_the_period_end() {
        let s = b"12345678901234567890";
        // 07081804 at t=1111111109 -> last six digits 081804.
        let (code, until) = totp(s, Algorithm::Sha1, 6, 30, 1_111_111_109_500).unwrap();
        assert_eq!(code, "081804");
        assert_eq!(until, 1_111_111_110_000);
        assert!(totp(s, Algorithm::Sha1, 5, 30, 0).is_err());
        assert!(totp(s, Algorithm::Sha1, 6, 0, 0).is_err());
        assert!(totp(&[], Algorithm::Sha1, 6, 30, 0).is_err());
    }

    #[test]
    fn base32_rfc4648_vectors_and_leniency() {
        for (enc, dec) in [("MY", "f"), ("MZXQ", "fo"), ("MZXW6", "foo"), ("MZXW6YQ", "foob"), ("MZXW6YTB", "fooba"), ("MZXW6YTBOI", "foobar")] {
            assert_eq!(base32_decode(enc).unwrap(), dec.as_bytes());
        }
        assert_eq!(base32_decode("mzxw 6ytb-oi======").unwrap(), b"foobar");
        assert_eq!(base32_decode("JBSWY3DPEHPK3PXP").unwrap(), b"Hello!\xde\xad\xbe\xef");
        assert_eq!(base32_decode("MZXW1"), Err(OtpError::BadSecret)); // 1 is not base32
        assert_eq!(base32_decode("  "), Err(OtpError::BadSecret));
    }

    #[test]
    fn parses_key_uri_format() {
        let a = parse_otpauth("otpauth://totp/Example:alice@google.com?secret=JBSWY3DPEHPK3PXP&issuer=Example").unwrap();
        assert_eq!((a.issuer.as_str(), a.account.as_str()), ("Example", "alice@google.com"));
        assert_eq!(a.secret, b"Hello!\xde\xad\xbe\xef");
        assert_eq!((a.algorithm, a.digits, a.period), (Algorithm::Sha1, 6, 30));

        let b = parse_otpauth(
            "OTPAUTH://TOTP/ACME%20Co:john.doe%40email.com?secret=HXDMVJECJJWSRB3HWIZR4IFUGFTMXBOZ&issuer=ACME+Corp&algorithm=SHA256&digits=8&period=60&image=x",
        )
        .unwrap();
        assert_eq!((b.issuer.as_str(), b.account.as_str()), ("ACME Corp", "john.doe@email.com"));
        assert_eq!((b.algorithm, b.digits, b.period), (Algorithm::Sha256, 8, 60));

        let c = parse_otpauth("otpauth://totp/bob?secret=MZXW6YTBOI").unwrap();
        assert_eq!((c.issuer.as_str(), c.account.as_str()), ("", "bob"));
        assert!(!format!("{c:?}").contains("102")); // secret bytes never printed
    }

    #[test]
    fn rejects_what_it_cannot_use() {
        assert_eq!(parse_otpauth("https://example.com"), Err(OtpError::NotOtpauth));
        assert_eq!(parse_otpauth("otp-from-phone://pair?v=1"), Err(OtpError::NotOtpauth));
        assert_eq!(parse_otpauth("otpauth://hotp/x?secret=MZXW6&counter=1"), Err(OtpError::Hotp));
        assert_eq!(parse_otpauth("otpauth://totp/x?issuer=y"), Err(OtpError::NoSecret));
        assert_eq!(parse_otpauth("otpauth://totp/x?secret=0000"), Err(OtpError::BadSecret));
        assert_eq!(parse_otpauth("otpauth://totp/x?secret=MZXW6&digits=10"), Err(OtpError::Digits));
        assert_eq!(parse_otpauth("otpauth://totp/x?secret=MZXW6&period=0"), Err(OtpError::Period));
        assert_eq!(parse_otpauth("otpauth://totp/x?secret=MZXW6&algorithm=MD5"), Err(OtpError::Algorithm("MD5".into())));
        assert_eq!(parse_otpauth("otpauth://totp/x%?secret=MZXW6"), Err(OtpError::Encoding));
    }

    #[test]
    fn manual_key_uses_common_defaults() {
        let a = account_from_key(" GitHub ", "alice", "jbsw y3dp ehpk 3pxp").unwrap();
        assert_eq!((a.issuer.as_str(), a.digits, a.period, a.algorithm), ("GitHub", 6, 30, Algorithm::Sha1));
        assert!(account_from_key("x", "y", "not a key!").is_err());
    }

    #[test]
    fn registrable_domains() {
        let rd = |o: &str| registrable_domain(o);
        assert_eq!(rd("https://github.com").as_deref(), Some("github.com"));
        assert_eq!(rd("https://accounts.google.com").as_deref(), Some("google.com"));
        assert_eq!(rd("https://login.bank.co.uk:8443").as_deref(), Some("bank.co.uk"));
        assert_eq!(rd("https://WWW.Example.COM.").as_deref(), Some("example.com"));
        // Private-section suffixes: each user's site is its own domain.
        assert_eq!(rd("https://alice.github.io").as_deref(), Some("alice.github.io"));
        // Lookalikes stay distinct.
        assert_eq!(rd("https://github.com.evil.net").as_deref(), Some("evil.net"));
        assert_eq!(rd("http://github.com"), None);
        assert_eq!(rd("https://192.168.1.10"), None);
        assert_eq!(rd("https://[::1]"), None);
        assert_eq!(rd("https://co.uk"), None);
        assert_eq!(rd("https://localhost"), None);
    }
}
