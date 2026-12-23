//! Section 5: the pairing offer carried in the QR code.
//!
//!   otp-from-phone://pair?v=1&id=<pair_id b64url>&psk=<psk b64url>&name=<laptop name, percent-encoded>
//!
//! The 120 s expiry and "single use" are enforced by the hosts (the engines are clock-free): the
//! helper forgets the offer after use or expiry, and the phone calls `cancel_pairing` on a timer.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use thiserror::Error;
use zeroize::ZeroizeOnDrop;

pub const OFFER_TTL_SECS: u64 = 120;
pub const MAX_FAILED_ATTEMPTS: u8 = 3;
const MAX_NAME_CHARS: usize = 64;
// Hyphens, not underscores: a URI scheme may not contain "_".
const PREFIX: &str = "otp-from-phone://pair?";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum OfferError {
    #[error("not an OTP from phone pairing link")]
    BadScheme,
    #[error("unsupported pairing version {0:?}")]
    UnsupportedVersion(String),
    #[error("missing field {0}")]
    Missing(&'static str),
    #[error("field {0} is malformed")]
    Malformed(&'static str),
    #[error("randomness unavailable")]
    Random,
}

/// One-time pairing secret. The PSK is wiped when this is dropped.
#[derive(Clone, ZeroizeOnDrop)]
pub struct Offer {
    #[zeroize(skip)]
    pub id: [u8; 8],
    pub psk: [u8; 32],
    #[zeroize(skip)]
    pub name: String,
}

impl std::fmt::Debug for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Offer {{ id: {:02x?}, name: {:?}, psk: <hidden> }}", self.id, self.name)
    }
}

impl Offer {
    pub fn generate(name: &str) -> Result<Self, OfferError> {
        let mut id = [0u8; 8];
        let mut psk = [0u8; 32];
        getrandom::getrandom(&mut id).map_err(|_| OfferError::Random)?;
        getrandom::getrandom(&mut psk).map_err(|_| OfferError::Random)?;
        let name: String = name.chars().filter(|c| !c.is_control()).take(MAX_NAME_CHARS).collect();
        Ok(Self { id, psk, name })
    }

    pub fn to_uri(&self) -> String {
        format!(
            "{PREFIX}v=1&id={}&psk={}&name={}",
            B64.encode(self.id),
            B64.encode(self.psk),
            pct_encode(&self.name)
        )
    }

    pub fn parse(uri: &str) -> Result<Self, OfferError> {
        let rest = uri.trim().strip_prefix(PREFIX).ok_or(OfferError::BadScheme)?;
        let (mut v, mut id, mut psk, mut name) = (None, None, None, None);
        for part in rest.split('&') {
            if let Some((k, val)) = part.split_once('=') {
                match k {
                    "v" => v = Some(val),
                    "id" => id = Some(val),
                    "psk" => psk = Some(val),
                    "name" => name = Some(val),
                    _ => {} // unknown keys ignored, like message fields
                }
            }
        }
        let v = v.ok_or(OfferError::Missing("v"))?;
        if v != "1" {
            return Err(OfferError::UnsupportedVersion(v.to_string()));
        }
        let id: [u8; 8] = decode_fixed(id.ok_or(OfferError::Missing("id"))?, "id")?;
        let psk: [u8; 32] = decode_fixed(psk.ok_or(OfferError::Missing("psk"))?, "psk")?;
        let name = pct_decode(name.unwrap_or("")).ok_or(OfferError::Malformed("name"))?;
        if name.chars().any(|c| c.is_control()) || name.chars().count() > MAX_NAME_CHARS {
            return Err(OfferError::Malformed("name"));
        }
        Ok(Self { id, psk, name })
    }
}

fn decode_fixed<const N: usize>(s: &str, field: &'static str) -> Result<[u8; N], OfferError> {
    let v = B64.decode(s).map_err(|_| OfferError::Malformed(field))?;
    v.try_into().map_err(|_| OfferError::Malformed(field))
}

fn pct_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn pct_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_including_awkward_names() {
        for name in ["laptop", "Xian's Laptop & Co", "ラップトップ", "a=b&c=d", ""] {
            let o = Offer::generate(name).unwrap();
            let back = Offer::parse(&o.to_uri()).unwrap();
            assert_eq!((back.id, back.psk, &back.name), (o.id, o.psk, &o.name), "{name}");
        }
    }

    #[test]
    fn fixed_vector() {
        let o = Offer { id: [1; 8], psk: [2; 32], name: "My PC".into() };
        assert_eq!(
            o.to_uri(),
            "otp-from-phone://pair?v=1&id=AQEBAQEBAQE&psk=AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI&name=My%20PC"
        );
    }

    #[test]
    fn generated_offers_are_random() {
        let (a, b) = (Offer::generate("x").unwrap(), Offer::generate("x").unwrap());
        assert_ne!(a.psk, b.psk);
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn rejects_bad_input() {
        let good = Offer::generate("x").unwrap().to_uri();
        assert_eq!(Offer::parse("https://example.com").unwrap_err(), OfferError::BadScheme);
        assert!(matches!(Offer::parse(&good.replace("v=1", "v=2")), Err(OfferError::UnsupportedVersion(_))));
        assert_eq!(Offer::parse("otp-from-phone://pair?v=1&id=AQEBAQEBAQE").unwrap_err(), OfferError::Missing("psk"));
        assert_eq!(
            Offer::parse("otp-from-phone://pair?v=1&id=AQE&psk=AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI").unwrap_err(),
            OfferError::Malformed("id")
        );
        assert!(matches!(
            Offer::parse("otp-from-phone://pair?v=1&id=AQEBAQEBAQE&psk=AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI&name=%00"),
            Err(OfferError::Malformed("name"))
        ));
        assert!(Offer::parse("otp-from-phone://pair?v=1&id=AQEBAQEBAQE&psk=AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI&name=%ZZ").is_err());
    }

    #[test]
    fn debug_never_shows_psk() {
        let o = Offer { id: [1; 8], psk: [2; 32], name: "n".into() };
        assert!(!format!("{o:?}").contains("AgIC"));
        assert!(format!("{o:?}").contains("hidden"));
    }
}
