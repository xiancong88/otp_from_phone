//! Section 6: application messages, CBOR-encoded.
//!
//! Every message is a map with `t` (type) and `id` (request id, echoed in the reply).
//! Unknown keys are ignored so minor versions can add fields. An unknown `t` is reported as
//! [`DecodeError::Unsupported`] so the receiver can answer with `error: unsupported`.

use ciborium::value::Value;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PROTO_VERSION: u64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NoMatch,
    Denied,
    Timeout,
    Busy,
    LockedOut,
    RateLimited,
    Unsupported,
    Malformed,
    /// A code from a newer peer that this build does not know.
    #[serde(other)]
    Unknown,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Message {
    Hello {
        id: u64,
        proto: u64,
        app: String,
        /// The connection's ATT MTU, from the phone. Windows doesn't tell the helper, which would
        /// otherwise have to send the smallest packets. Omitted if unknown (and by older phones).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtu: Option<u16>,
    },
    GetCode {
        id: u64,
        origin: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        username: Option<String>,
        /// The site's icon (small PNG) as the browser shows it, sent the first time for a site so
        /// the phone can show it next to the account. Display only: never used to decide anything.
        #[serde(default, skip_serializing_if = "Option::is_none", with = "serde_bytes")]
        icon: Option<Vec<u8>>,
    },
    Code {
        id: u64,
        code: String,
        /// Unix milliseconds.
        valid_until: u64,
        label: String,
        /// Several entries are linked to this domain, so the extension may offer to remember which
        /// account the user signs in with. Omitted when false (older peers never send it).
        #[serde(default, skip_serializing_if = "is_false")]
        multi: bool,
    },
    Enroll {
        id: u64,
        origin: String,
        typed: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        username: Option<String>,
    },
    Bound {
        id: u64,
        label: String,
    },
    Ping {
        id: u64,
    },
    Pong {
        id: u64,
    },
    Unpair {
        id: u64,
    },
    /// The computer no longer wants the answer to its `get_code` with id `request` (the tab was
    /// closed, say). No reply. An older phone answers `unsupported` and goes on asking the user.
    Cancel {
        id: u64,
        request: u64,
    },
    Error {
        id: u64,
        code: ErrorCode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

const KNOWN_TYPES: &[&str] = &[
    "hello", "get_code", "code", "enroll", "bound", "ping", "pong", "unpair", "cancel", "error",
];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DecodeError {
    /// Well-formed map with a `t` this build does not know. Reply `error: unsupported`.
    #[error("unsupported message type {t:?}")]
    Unsupported { id: Option<u64>, t: String },
    /// Not CBOR, not a map, missing/mistyped fields. Reply `error: malformed`.
    #[error("malformed message")]
    Malformed { id: Option<u64> },
}

impl DecodeError {
    pub fn id(&self) -> Option<u64> {
        match self {
            Self::Unsupported { id, .. } | Self::Malformed { id } => *id,
        }
    }

    /// The `error` message to send back for this failure.
    pub fn to_reply(&self) -> Message {
        let code = match self {
            Self::Unsupported { .. } => ErrorCode::Unsupported,
            Self::Malformed { .. } => ErrorCode::Malformed,
        };
        Message::Error { id: self.id().unwrap_or(0), code, message: None }
    }
}

impl Message {
    pub fn id(&self) -> u64 {
        match self {
            Self::Hello { id, .. }
            | Self::GetCode { id, .. }
            | Self::Code { id, .. }
            | Self::Enroll { id, .. }
            | Self::Bound { id, .. }
            | Self::Ping { id }
            | Self::Pong { id }
            | Self::Unpair { id }
            | Self::Cancel { id, .. }
            | Self::Error { id, .. } => *id,
        }
    }

    pub fn error(id: u64, code: ErrorCode, message: &str) -> Self {
        Self::Error { id, code, message: Some(message.to_string()) }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        ciborium::into_writer(self, &mut out).expect("encoding to a Vec cannot fail");
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let value: Value =
            ciborium::from_reader(bytes).map_err(|_| DecodeError::Malformed { id: None })?;
        let map = match &value {
            Value::Map(m) => m,
            _ => return Err(DecodeError::Malformed { id: None }),
        };
        let get = |key: &str| {
            map.iter()
                .find(|(k, _)| matches!(k, Value::Text(s) if s == key))
                .map(|(_, v)| v)
        };
        let id = match get("id") {
            Some(Value::Integer(i)) => u64::try_from(*i).ok(),
            _ => None,
        };
        let t = match get("t") {
            Some(Value::Text(s)) => s.clone(),
            _ => return Err(DecodeError::Malformed { id }),
        };
        if !KNOWN_TYPES.contains(&t.as_str()) {
            return Err(DecodeError::Unsupported { id, t });
        }
        value.deserialized::<Message>().map_err(|_| DecodeError::Malformed { id })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn all() -> Vec<Message> {
        vec![
            Message::Hello { id: 1, proto: 1, app: "0.1".into(), mtu: None },
            Message::Hello { id: 1, proto: 1, app: "0.1".into(), mtu: Some(517) },
            Message::Cancel { id: 7, request: 3 },
            Message::GetCode { id: 2, origin: "https://example.com".into(), username: None, icon: None },
            Message::GetCode {
                id: 3,
                origin: "https://example.com".into(),
                username: Some("alice".into()),
                icon: None,
            },
            Message::Code { id: 2, code: "123456".into(), valid_until: 1_700_000_030_000, label: "alice@example.com".into(), multi: false },
            Message::Enroll { id: 4, origin: "https://example.com".into(), typed: "654321".into(), username: None },
            Message::Bound { id: 4, label: "alice@example.com".into() },
            Message::Ping { id: 5 },
            Message::Pong { id: 5 },
            Message::Unpair { id: 6 },
            Message::Error { id: 2, code: ErrorCode::NoMatch, message: None },
            Message::Error { id: 2, code: ErrorCode::LockedOut, message: Some("x".into()) },
        ]
    }

    #[test]
    fn roundtrip_all() {
        for m in all() {
            assert_eq!(Message::decode(&m.encode()).unwrap(), m, "{m:?}");
        }
    }

    /// Byte-exact vectors: if these change, the wire format changed.
    #[test]
    fn wire_vectors() {
        // {"t":"ping","id":5}
        assert_eq!(hex(&Message::Ping { id: 5 }.encode()), "a26174647069 6e676269 6405".replace(' ', ""));
        // {"t":"get_code","id":2,"origin":"https://example.com"}  (username omitted when None)
        let m = Message::GetCode { id: 2, origin: "https://example.com".into(), username: None, icon: None };
        assert_eq!(
            hex(&m.encode()),
            "a3617468 6765745f636f6465 626964 02 666f726967696e 73 68747470733a2f2f6578616d706c652e636f6d"
                .replace(' ', "")
        );
        // {"t":"error","id":0,"code":"no_match"}
        let m = Message::Error { id: 0, code: ErrorCode::NoMatch, message: None };
        assert_eq!(
            hex(&m.encode()),
            "a3 6174 65 6572726f72 6269 64 00 64 636f6465 68 6e6f5f6d61746368".replace(' ', "")
        );
    }

    #[test]
    fn unknown_keys_ignored() {
        let v = Value::Map(vec![
            (Value::Text("t".into()), Value::Text("ping".into())),
            (Value::Text("id".into()), Value::Integer(9.into())),
            (Value::Text("future".into()), Value::Text("field".into())),
        ]);
        let mut b = Vec::new();
        ciborium::into_writer(&v, &mut b).unwrap();
        assert_eq!(Message::decode(&b).unwrap(), Message::Ping { id: 9 });
    }

    #[test]
    fn unknown_type_is_unsupported_with_id() {
        let v = Value::Map(vec![
            (Value::Text("t".into()), Value::Text("teleport".into())),
            (Value::Text("id".into()), Value::Integer(9.into())),
        ]);
        let mut b = Vec::new();
        ciborium::into_writer(&v, &mut b).unwrap();
        let e = Message::decode(&b).unwrap_err();
        assert_eq!(e, DecodeError::Unsupported { id: Some(9), t: "teleport".into() });
        assert_eq!(
            e.to_reply(),
            Message::Error { id: 9, code: ErrorCode::Unsupported, message: None }
        );
    }

    #[test]
    fn malformed_cases() {
        assert!(matches!(Message::decode(&[0xff, 0xff]), Err(DecodeError::Malformed { .. })));
        assert!(matches!(Message::decode(&[0x01]), Err(DecodeError::Malformed { .. })), "not a map");
        // Known type, missing required field (get_code without origin).
        let v = Value::Map(vec![
            (Value::Text("t".into()), Value::Text("get_code".into())),
            (Value::Text("id".into()), Value::Integer(3.into())),
        ]);
        let mut b = Vec::new();
        ciborium::into_writer(&v, &mut b).unwrap();
        assert_eq!(Message::decode(&b), Err(DecodeError::Malformed { id: Some(3) }));
    }

    #[test]
    fn unknown_error_code_tolerated() {
        let v = Value::Map(vec![
            (Value::Text("t".into()), Value::Text("error".into())),
            (Value::Text("id".into()), Value::Integer(1.into())),
            (Value::Text("code".into()), Value::Text("brand_new".into())),
        ]);
        let mut b = Vec::new();
        ciborium::into_writer(&v, &mut b).unwrap();
        assert!(matches!(
            Message::decode(&b).unwrap(),
            Message::Error { code: ErrorCode::Unknown, .. }
        ));
    }

    #[test]
    fn hello_mtu_is_optional_on_the_wire() {
        // {"t":"hello","id":1,"proto":1,"app":"0.1"}: what every version so far has sent.
        let old = "a4 6174 6568656c6c6f 626964 01 6570726f746f 01 63617070 63302e31".replace(' ', "");
        let without = Message::Hello { id: 1, proto: 1, app: "0.1".into(), mtu: None };
        assert_eq!(hex(&without.encode()), old);
        assert_eq!(Message::decode(&without.encode()).unwrap(), without);
    }

    #[test]
    fn code_multi_flag_is_optional_on_the_wire() {
        let without = Message::Code { id: 2, code: "1".into(), valid_until: 3, label: "a".into(), multi: false };
        let with = Message::Code { id: 2, code: "1".into(), valid_until: 3, label: "a".into(), multi: true };
        let (mut a, mut b) = (Vec::new(), Vec::new());
        ciborium::into_writer(&without, &mut a).unwrap();
        ciborium::into_writer(&with, &mut b).unwrap();
        // false is not sent, so older peers see exactly what they always saw...
        assert!(b.len() > a.len());
        assert!(!a.windows(5).any(|w| w == b"multi"));
        // ...and a message from an older phone (no field) reads as false.
        assert_eq!(ciborium::from_reader::<Message, _>(&a[..]).unwrap(), without);
        assert_eq!(ciborium::from_reader::<Message, _>(&b[..]).unwrap(), with);
    }

    #[test]
    fn get_code_icon_is_optional_bytes_on_the_wire() {
        let icon = vec![0x89, b'P', b'N', b'G', 0, 1, 2, 3];
        let m = Message::GetCode { id: 9, origin: "https://a.example".into(), username: None, icon: Some(icon.clone()) };
        let mut buf = Vec::new();
        ciborium::into_writer(&m, &mut buf).unwrap();
        // Encoded as a CBOR byte string (major type 2), not an array of numbers.
        assert!(buf.windows(icon.len() + 1).any(|w| w[0] == 0x48 && w[1..] == icon[..]));
        assert_eq!(ciborium::from_reader::<Message, _>(&buf[..]).unwrap(), m);
    }
}
