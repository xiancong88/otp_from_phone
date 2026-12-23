//! Helper engine <-> phone engine, with the BLE link simulated as in-order packet queues.

use otp_from_phone_proto::helper::{HelperEngine, HelperEvent};
use otp_from_phone_proto::msg::ErrorCode;
use otp_from_phone_proto::noise::{dev, Keypair};
use otp_from_phone_proto::phone::{PhoneEngine, PhoneEvent};

const C: &str = "conn"; // the BLE connection these tests use

struct Rig {
    helper: HelperEngine,
    phone: PhoneEngine,
    phone_events: Vec<PhoneEvent>,
    helper_events: Vec<HelperEvent>,
    /// Every packet that crossed the "air", for replay/tamper tests.
    wire_to_phone: Vec<Vec<u8>>,
}

impl Rig {
    fn new(mtu: Option<usize>) -> Self {
        let (hk, pk) = (dev::helper_keypair(), dev::phone_keypair());
        let mut helper = HelperEngine::new(hk.clone(), pk.public(), "helper-test");
        let mut phone = PhoneEngine::new(pk, vec![hk.public()], "phone-test");
        if let Some(m) = mtu {
            helper.set_mtu(m);
            phone.set_mtu(C, m);
        }
        Rig { helper, phone, phone_events: vec![], helper_events: vec![], wire_to_phone: vec![] }
    }

    /// Deliver helper->phone packets, then pump replies back and forth until quiet.
    fn pump_to_phone(&mut self, packets: Vec<Vec<u8>>) {
        let mut to_phone = packets;
        loop {
            let mut to_helper = Vec::new();
            for p in to_phone.drain(..) {
                self.wire_to_phone.push(p.clone());
                let o = self.phone.on_packet(C, &p);
                to_helper.extend(o.send);
                self.phone_events.extend(o.events);
            }
            if to_helper.is_empty() {
                break;
            }
            for p in to_helper {
                let o = self.helper.on_packet(&p);
                to_phone.extend(o.send);
                self.helper_events.extend(o.events);
            }
            if to_phone.is_empty() {
                break;
            }
        }
    }

    fn connect(&mut self) {
        let m1 = self.helper.start().unwrap();
        self.pump_to_phone(m1);
    }

    /// The phone's handle for the newest request (not the helper's id, which restarts per session).
    fn asked(&self) -> u64 {
        let ids = self.phone_events.iter().filter_map(|e| match e {
            PhoneEvent::ApprovalRequested { id, .. } => Some(*id),
            _ => None,
        });
        ids.last().expect("a request")
    }

    fn deliver_to_helper(&mut self, packets: Vec<Vec<u8>>) {
        for p in packets {
            let o = self.helper.on_packet(&p);
            self.helper_events.extend(o.events);
            // helper replies (e.g. pong to a phone ping) go back
            if !o.send.is_empty() {
                self.pump_to_phone(o.send);
            }
        }
    }
}

const MTUS: [Option<usize>; 3] = [None, Some(64), Some(247)];

#[test]
fn full_get_code_flow_at_every_mtu() {
    for mtu in MTUS {
        let mut r = Rig::new(mtu);
        r.connect();
        assert!(r.helper.is_ready() && r.phone.is_ready(C), "mtu {mtu:?}");
        assert!(r.helper_events.contains(&HelperEvent::Ready));
        assert!(r.helper_events.iter().any(|e| matches!(e, HelperEvent::Hello { app } if app == "phone-test")));
        assert!(r.phone_events.iter().any(|e| matches!(e, PhoneEvent::Hello { app } if app == "helper-test")));

        let (id, pk) = r.helper.request_code("https://example.com", Some("alice")).unwrap();
        r.pump_to_phone(pk);
        let ask = r.phone_events.iter().find_map(|e| match e {
            PhoneEvent::ApprovalRequested { origin, username, .. } => Some((origin.clone(), username.clone())),
            _ => None,
        });
        assert_eq!(ask, Some(("https://example.com".to_string(), Some("alice".to_string()))));
        assert!(r.phone_events.iter().all(|e| !matches!(e, PhoneEvent::ApprovalRequested { icon: Some(_), .. })));

        // Nothing is released until the host approves.
        assert!(!r.helper_events.iter().any(|e| matches!(e, HelperEvent::Code { .. })));

        let (conn, out) = r.phone.approve(r.asked(), "123456", 1_700_000_030_000, "alice@example.com", true).unwrap();
        assert_eq!(conn, C);
        r.deliver_to_helper(out.send);
        assert!(r.helper_events.contains(&HelperEvent::Code {
            id,
            code: "123456".into(),
            valid_until: 1_700_000_030_000,
            label: "alice@example.com".into(),
            multi: true,
        }));
    }
}

#[test]
fn deny_and_timeout_codes_reach_helper() {
    for code in [ErrorCode::Denied, ErrorCode::Timeout, ErrorCode::LockedOut] {
        let mut r = Rig::new(None);
        r.connect();
        let (id, pk) = r.helper.request_code("https://example.com", None).unwrap();
        r.pump_to_phone(pk);
        let (_, out) = r.phone.deny(r.asked(), code).unwrap();
        r.deliver_to_helper(out.send);
        assert!(r.helper_events.iter().any(|e| matches!(e, HelperEvent::Error { id: i, code: c, .. } if *i == id && *c == code)));
    }
}

#[test]
fn second_request_while_pending_gets_busy() {
    let mut r = Rig::new(Some(247));
    r.connect();
    let (_, p1) = r.helper.request_code("https://a.example", None).unwrap();
    r.pump_to_phone(p1);
    let first = r.asked();
    let (id2, p2) = r.helper.request_code("https://b.example", None).unwrap();
    r.pump_to_phone(p2);
    assert!(r.helper_events.iter().any(|e| matches!(e, HelperEvent::Error { id, code: ErrorCode::Busy, .. } if *id == id2)));
    // The first is still approvable.
    assert!(r.phone.approve(first, "000000", 0, "x", false).is_ok());
    // Approving twice, or an unknown id, is refused.
    assert!(r.phone.approve(first, "000000", 0, "x", false).is_err());
    assert!(r.phone.deny(first + 999, ErrorCode::Denied).is_err());
}

#[test]
fn ping_pong_both_ways() {
    let mut r = Rig::new(None);
    r.connect();
    let (id, p) = r.helper.ping().unwrap();
    r.pump_to_phone(p);
    assert!(r.helper_events.contains(&HelperEvent::Pong { id }));
}

#[test]
fn unknown_helper_gets_no_reply() {
    let phone_keys = dev::phone_keypair();
    let stranger = Keypair::generate().unwrap();
    let mut helper = HelperEngine::new(stranger.clone(), phone_keys.public(), "evil");
    // Phone only trusts the dev helper.
    let mut phone = PhoneEngine::new(phone_keys, vec![dev::helper_keypair().public()], "p");
    let mut sent = 0;
    for p in helper.start().unwrap() {
        let o = phone.on_packet(C, &p);
        sent += o.send.len();
        if !o.events.is_empty() {
            assert_eq!(o.events, vec![PhoneEvent::UnknownHelperRejected { helper: stranger.public() }]);
        }
    }
    assert_eq!(sent, 0, "phone must stay silent");
    assert!(!phone.is_ready(C));
}

#[test]
fn wrong_phone_key_is_silent_failure() {
    // Helper pinned a different phone key than the one it reached.
    let imposter = Keypair::generate().unwrap();
    let hk = dev::helper_keypair();
    let mut helper = HelperEngine::new(hk.clone(), dev::phone_keypair().public(), "h");
    let mut phone = PhoneEngine::new(imposter, vec![hk.public()], "p");
    for p in helper.start().unwrap() {
        let o = phone.on_packet(C, &p);
        assert!(o.send.is_empty());
    }
    assert!(!phone.is_ready(C));
}

#[test]
fn replayed_request_kills_the_session() {
    let mut r = Rig::new(Some(247));
    r.connect();
    let (_id, p) = r.helper.request_code("https://example.com", None).unwrap();
    r.pump_to_phone(p.clone());
    assert!(r.phone.is_ready(C));
    // Attacker replays the captured get_code.
    let before = r.phone_events.len();
    let o = r.phone.on_packet(C, &p[0]);
    assert!(o.send.is_empty());
    let id = r.asked();
    assert!(matches!(o.events.as_slice(), [PhoneEvent::RequestCancelled { id: i }, PhoneEvent::ChannelError(_)] if *i == id));
    assert!(!r.phone.is_ready(C));
    assert_eq!(r.phone_events.len(), before);
}

#[test]
fn tampered_packet_kills_the_session() {
    let mut r = Rig::new(Some(247));
    r.connect();
    let (_id, mut p) = r.helper.request_code("https://example.com", None).unwrap();
    let last = p.len() - 1;
    let n = p[last].len() - 1;
    p[last][n] ^= 0x01;
    let mut errored = false;
    for pk in p {
        let o = r.phone.on_packet(C, &pk);
        errored |= o.events.iter().any(|e| matches!(e, PhoneEvent::ChannelError(_)));
    }
    assert!(errored);
    assert!(!r.phone.is_ready(C));
}

#[test]
fn reconnect_gets_fresh_session_and_clears_pending() {
    let mut r = Rig::new(Some(247));
    r.connect();
    let (_id, p) = r.helper.request_code("https://example.com", None).unwrap();
    r.pump_to_phone(p);
    let first_connect_wire = r.wire_to_phone[0].clone();

    // Link drops; both sides restart.
    r.phone.disconnected(C);
    r.helper_events.clear();
    r.connect();
    assert!(r.phone.is_ready(C) && r.helper.is_ready());
    // Pending request from the dead session is gone, so a new one is not "busy".
    let (_id2, p) = r.helper.request_code("https://example.com", None).unwrap();
    r.pump_to_phone(p);
    assert!(!r.helper_events.iter().any(|e| matches!(e, HelperEvent::Error { code: ErrorCode::Busy, .. })));
    // Replaying the old handshake message 1 onto the new session is garbage, not a new session.
    let o = r.phone.on_packet(C, &first_connect_wire);
    assert!(o.send.is_empty());
}

#[test]
fn unpair_from_helper_resets_phone() {
    let mut r = Rig::new(None);
    r.connect();
    let p = r.helper.unpair().unwrap();
    r.pump_to_phone(p);
    assert!(r.phone_events.iter().any(|e| matches!(e, PhoneEvent::Unpaired { .. })));
    assert!(!r.phone.is_ready(C));
}

/// A hand-driven helper: lets tests send arbitrary (even malformed) plaintext through the real
/// handshake + encryption, bypassing HelperEngine's own validation.
struct RawHelper {
    t: otp_from_phone_proto::noise::Transport,
}

impl RawHelper {
    fn connect(phone: &mut PhoneEngine) -> Self {
        use otp_from_phone_proto::frag::{fragment, Reassembler};
        use otp_from_phone_proto::noise::Handshake;
        let (hk, pk) = (dev::helper_keypair(), dev::phone_keypair());
        let mut hs = Handshake::ik_initiator(&hk, &pk.public()).unwrap();
        let m1 = hs.write_message(b"").unwrap();
        let mut reply = Vec::new();
        for p in fragment(&m1, 20).unwrap() {
            reply.extend(phone.on_packet(C, &p).send);
        }
        let mut r = Reassembler::new();
        let mut m2 = None;
        for p in reply {
            m2 = r.push(&p).unwrap();
        }
        hs.read_message(&m2.unwrap()).unwrap();
        RawHelper { t: hs.into_transport().unwrap() }
    }

    /// Send raw CBOR and return the phone's decoded reply, if any.
    fn send(&mut self, phone: &mut PhoneEngine, cbor: &[u8]) -> (Option<otp_from_phone_proto::msg::Message>, Vec<PhoneEvent>) {
        use otp_from_phone_proto::frag::{fragment, Reassembler};
        let ct = self.t.encrypt(cbor).unwrap();
        let (mut resp, mut events) = (Vec::new(), Vec::new());
        for p in fragment(&ct, 20).unwrap() {
            let o = phone.on_packet(C, &p);
            resp.extend(o.send);
            events.extend(o.events);
        }
        let mut ra = Reassembler::new();
        let mut wire = None;
        for p in resp {
            wire = ra.push(&p).unwrap();
        }
        let msg = wire.map(|w| otp_from_phone_proto::msg::Message::decode(&self.t.decrypt(&w).unwrap()).unwrap());
        (msg, events)
    }
}

fn cbor_map(pairs: &[(&str, ciborium::value::Value)]) -> Vec<u8> {
    use ciborium::value::Value;
    let v = Value::Map(pairs.iter().map(|(k, v)| (Value::Text((*k).into()), v.clone())).collect());
    let mut b = Vec::new();
    ciborium::into_writer(&v, &mut b).unwrap();
    b
}

fn txt(s: &str) -> ciborium::value::Value {
    ciborium::value::Value::Text(s.into())
}

#[test]
fn unsupported_message_type_gets_error_and_session_survives() {
    use otp_from_phone_proto::msg::Message;
    let mut phone = PhoneEngine::new(dev::phone_keypair(), vec![dev::helper_keypair().public()], "p");
    let mut h = RawHelper::connect(&mut phone);
    let (m, _) = h.send(&mut phone, &cbor_map(&[("t", txt("teleport")), ("id", 42.into())]));
    assert_eq!(m, Some(Message::Error { id: 42, code: ErrorCode::Unsupported, message: None }));
    assert!(phone.is_ready(C));
}

#[test]
fn phone_rejects_non_https_origin_itself() {
    use otp_from_phone_proto::msg::Message;
    let mut phone = PhoneEngine::new(dev::phone_keypair(), vec![dev::helper_keypair().public()], "p");
    let mut h = RawHelper::connect(&mut phone);
    for origin in ["http://example.com", "example.com", "javascript:alert(1)", ""] {
        let (m, ev) = h.send(&mut phone, &cbor_map(&[("t", txt("get_code")), ("id", 7.into()), ("origin", txt(origin))]));
        assert!(matches!(m, Some(Message::Error { id: 7, code: ErrorCode::Malformed, .. })), "{origin}");
        assert!(!ev.iter().any(|e| matches!(e, PhoneEvent::ApprovalRequested { .. })), "no approval UI for {origin}");
    }
}

#[test]
fn malformed_message_gets_error_and_session_survives() {
    use otp_from_phone_proto::msg::Message;
    let mut phone = PhoneEngine::new(dev::phone_keypair(), vec![dev::helper_keypair().public()], "p");
    let mut h = RawHelper::connect(&mut phone);
    // get_code without origin
    let (m, _) = h.send(&mut phone, &cbor_map(&[("t", txt("get_code")), ("id", 3.into())]));
    assert_eq!(m, Some(Message::Error { id: 3, code: ErrorCode::Malformed, message: None }));
    assert!(phone.is_ready(C));
}

#[test]
fn helper_refuses_non_https_origin() {
    let mut r = Rig::new(None);
    r.connect();
    assert!(r.helper.request_code("http://example.com", None).is_err());
}

#[test]
fn icon_travels_with_the_request() {
    let mut r = Rig::new(Some(185));
    r.connect();
    let png = vec![0x89u8; 2500]; // a realistic 48 px icon size, several BLE packets
    let (_id, p) = r.helper.request_code_with_icon("https://example.com", None, Some(&png)).unwrap();
    r.pump_to_phone(p);
    let got = r.phone_events.iter().find_map(|e| match e {
        PhoneEvent::ApprovalRequested { icon, .. } => icon.clone(),
        _ => None,
    });
    assert_eq!(got, Some(png));
}
