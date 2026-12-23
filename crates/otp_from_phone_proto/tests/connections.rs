//! Several Bluetooth connections at once: two paired computers, strangers in range, and requests
//! that ended while the approval was still on the phone's screen.

use otp_from_phone_proto::helper::{HelperEngine, HelperEvent};
use otp_from_phone_proto::msg::ErrorCode;
use otp_from_phone_proto::noise::Keypair;
use otp_from_phone_proto::phone::{PhoneEngine, PhoneEvent};

struct Computer {
    engine: HelperEngine,
    conn: &'static str,
    events: Vec<HelperEvent>,
}

/// Deliver `packets` from `c`, then pump both ways until quiet. Returns the phone's events.
fn send(phone: &mut PhoneEngine, c: &mut Computer, packets: Vec<Vec<u8>>) -> Vec<PhoneEvent> {
    let (mut to_phone, mut seen) = (packets, vec![]);
    while !to_phone.is_empty() {
        for p in std::mem::take(&mut to_phone) {
            let o = phone.on_packet(c.conn, &p);
            seen.extend(o.events);
            deliver(c, o.send, &mut to_phone);
        }
    }
    seen
}

fn deliver(c: &mut Computer, packets: Vec<Vec<u8>>, replies: &mut Vec<Vec<u8>>) {
    for p in packets {
        let o = c.engine.on_packet(&p);
        c.events.extend(o.events);
        replies.extend(o.send);
    }
}

/// Subscribe and handshake on `conn`, as the computer does at the start of every session.
fn connect(phone: &mut PhoneEngine, keys: &Keypair, phone_keys: &Keypair, conn: &'static str) -> (Computer, Vec<PhoneEvent>) {
    let mut c = Computer { engine: HelperEngine::new(keys.clone(), phone_keys.public(), "h"), conn, events: vec![] };
    let mut seen = phone.restart(conn).events;
    let m1 = c.engine.start().unwrap();
    seen.extend(send(phone, &mut c, m1));
    assert!(phone.is_ready(conn));
    (c, seen)
}

/// Ask for a code; the phone's handle for the request, if it reached the user.
fn ask(phone: &mut PhoneEngine, c: &mut Computer, origin: &str) -> Option<u64> {
    let (_, p) = c.engine.request_code(origin, None).unwrap();
    send(phone, c, p).into_iter().find_map(|e| match e {
        PhoneEvent::ApprovalRequested { id, .. } => Some(id),
        _ => None,
    })
}

fn alive(phone: &mut PhoneEngine, c: &mut Computer) -> bool {
    let (id, p) = c.engine.ping().unwrap();
    send(phone, c, p);
    c.events.contains(&HelperEvent::Pong { id })
}

fn codes(c: &Computer) -> Vec<&str> {
    c.events.iter().filter_map(|e| if let HelperEvent::Code { code, .. } = e { Some(code.as_str()) } else { None }).collect()
}

fn cancelled(events: &[PhoneEvent], id: u64) -> bool {
    events.contains(&PhoneEvent::RequestCancelled { id })
}

fn keys<const N: usize>() -> [Keypair; N] {
    std::array::from_fn(|_| Keypair::generate().unwrap())
}

#[test]
fn two_paired_computers_stay_connected_and_get_their_own_codes() {
    let [pk, ak, bk] = keys();
    let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public(), bk.public()], "p");
    let (mut a, _) = connect(&mut phone, &ak, &pk, "a");
    let (mut b, _) = connect(&mut phone, &bk, &pk, "b");
    for _ in 0..3 {
        assert!(alive(&mut phone, &mut a) && alive(&mut phone, &mut b));
    }
    assert_eq!(phone.ready_count(), 2);

    // One request at a time: the other computer hears `busy`, and the first is still answered.
    let id = ask(&mut phone, &mut a, "https://a.example").unwrap();
    assert_eq!(ask(&mut phone, &mut b, "https://b.example"), None);
    assert!(b.events.iter().any(|e| matches!(e, HelperEvent::Error { code: ErrorCode::Busy, .. })));
    let (conn, out) = phone.approve(id, "111111", 0, "A", false).unwrap();
    assert_eq!(conn, "a", "the answer goes to the computer that asked");
    deliver(&mut a, out.send, &mut vec![]);
    assert_eq!((codes(&a), codes(&b)), (vec!["111111"], vec![]));

    let id = ask(&mut phone, &mut b, "https://b.example").unwrap();
    let (conn, out) = phone.approve(id, "222222", 0, "B", false).unwrap();
    assert_eq!(conn, "b");
    deliver(&mut b, out.send, &mut vec![]);
    assert_eq!((codes(&a), codes(&b)), (vec!["111111"], vec!["222222"]));
}

#[test]
fn strangers_cannot_disturb_a_session_or_its_request() {
    let [pk, ak, stranger] = keys();
    let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public()], "p");
    let (mut a, _) = connect(&mut phone, &ak, &pk, "a");
    let id = ask(&mut phone, &mut a, "https://a.example").unwrap();

    let mut events = phone.restart("x").events; // subscribes
    events.extend(phone.on_packet("x", &[3, 1, 2, 3]).events); // garbage message
    events.extend(phone.on_packet("x", &[0, 1]).events); // garbage framing
    for p in HelperEngine::new(stranger.clone(), pk.public(), "x").start().unwrap() {
        events.extend(phone.on_packet("x", &p).events); // a real handshake with an unpaired key
    }
    for conn in ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9"] {
        events.extend(phone.restart(conn).events); // more connections than the phone keeps
    }
    events.extend(phone.disconnected("x").events);

    assert!(!cancelled(&events, id));
    assert!(phone.is_ready("a"));
    let (_, out) = phone.approve(id, "111111", 0, "A", false).unwrap();
    deliver(&mut a, out.send, &mut vec![]);
    assert_eq!(codes(&a), ["111111"]);
    assert!(alive(&mut phone, &mut a));
}

#[test]
fn a_recorded_handshake_does_not_count_as_the_computer() {
    let [pk, ak] = keys();
    let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public()], "p");
    let mut a = Computer { engine: HelperEngine::new(ak.clone(), pk.public(), "h"), conn: "a", events: vec![] };
    let m1 = a.engine.start().unwrap();
    let recorded = m1.clone();
    send(&mut phone, &mut a, m1);
    let id = ask(&mut phone, &mut a, "https://a.example").unwrap();

    // Someone in range replays the computer's first message on a connection of their own.
    let mut events = vec![];
    for p in recorded {
        events.extend(phone.on_packet("x", &p).events);
    }
    assert!(events.is_empty(), "{events:?}");
    assert!(!phone.is_ready("x") && phone.is_ready("a"));
    assert_eq!(phone.ready_count(), 1);
    assert!(phone.approve(id, "111111", 0, "A", false).is_ok());
}

/// The link drops with GitHub's approval still on the phone's screen, and the next request is for
/// another site. The helper's ids restart per session, so both requests carry the same one.
#[test]
fn an_approval_from_a_dead_connection_cannot_answer_a_later_request() {
    let [pk, ak] = keys();
    let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public()], "p");
    let (mut a, _) = connect(&mut phone, &ak, &pk, "a");
    let old = ask(&mut phone, &mut a, "https://github.com").unwrap();
    assert!(cancelled(&phone.disconnected("a").events, old), "the host is told to close the approval");

    let (mut a, _) = connect(&mut phone, &ak, &pk, "a");
    let new = ask(&mut phone, &mut a, "https://other.example").unwrap();
    assert_ne!(old, new);
    assert!(phone.approve(old, "GITHUB", 0, "GitHub", false).is_err());
    assert!(phone.deny(old, ErrorCode::Denied).is_err());
    assert!(codes(&a).is_empty());

    // The stale answers didn't use up the live request.
    let (_, out) = phone.approve(new, "OTHER", 0, "Other", false).unwrap();
    deliver(&mut a, out.send, &mut vec![]);
    assert_eq!(codes(&a), ["OTHER"]);
}

#[test]
fn request_handles_differ_after_the_app_restarts() {
    let [pk, ak] = keys();
    let first = |_| {
        let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public()], "p");
        let (mut a, _) = connect(&mut phone, &ak, &pk, "a");
        ask(&mut phone, &mut a, "https://a.example").unwrap()
    };
    let ids: std::collections::HashSet<u64> = (0..5).map(first).collect();
    assert!(ids.len() > 1, "handles start at a random point: {ids:?}");
    assert!(ids.iter().all(|id| *id < 1 << 31), "they fit Android's int notification ids");
}

/// Android often doesn't report the old link's end when a computer reconnects.
#[test]
fn a_reconnecting_computer_replaces_its_own_old_session() {
    let [pk, ak, bk] = keys();
    let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public(), bk.public()], "p");
    let (mut b, _) = connect(&mut phone, &bk, &pk, "b");
    let (mut a, _) = connect(&mut phone, &ak, &pk, "a-old");
    let old = ask(&mut phone, &mut a, "https://a.example").unwrap();

    let (mut a, events) = connect(&mut phone, &ak, &pk, "a-new");
    assert!(cancelled(&events, old));
    assert!(!phone.is_ready("a-old"));
    assert!(ask(&mut phone, &mut a, "https://a.example").is_some(), "not `busy` because of the dead request");
    assert!(alive(&mut phone, &mut b), "the other computer is unaffected");
}

#[test]
fn removing_one_computer_ends_only_its_session() {
    let [pk, ak, bk] = keys();
    let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public(), bk.public()], "p");
    let (mut a, _) = connect(&mut phone, &ak, &pk, "a");
    let (mut b, _) = connect(&mut phone, &bk, &pk, "b");
    let id = ask(&mut phone, &mut a, "https://a.example").unwrap();
    assert!(cancelled(&phone.set_paired_helpers(vec![bk.public()]).events, id));
    assert!(!phone.is_ready("a") && alive(&mut phone, &mut b));

    // `unpair` from the computer itself does the same.
    let p = b.engine.unpair().unwrap();
    assert!(send(&mut phone, &mut b, p).contains(&PhoneEvent::Unpaired { helper: bk.public() }));
    assert_eq!(phone.ready_count(), 0);
}

#[test]
fn starting_to_pair_cancels_the_waiting_request() {
    let [pk, ak] = keys();
    let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public()], "p");
    let (mut a, _) = connect(&mut phone, &ak, &pk, "a");
    let id = ask(&mut phone, &mut a, "https://a.example").unwrap();
    assert!(cancelled(&phone.begin_pairing([5; 32]).events, id));
    assert_eq!(phone.ready_count(), 0);
}

#[test]
fn a_computer_can_take_its_request_back() {
    let [pk, ak, bk] = keys();
    let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public(), bk.public()], "p");
    let (mut a, _) = connect(&mut phone, &ak, &pk, "a");
    let (mut b, _) = connect(&mut phone, &bk, &pk, "b");

    let (first, p) = a.engine.request_code("https://a.example", None).unwrap();
    let asked = send(&mut phone, &mut a, p);
    let id = asked.iter().find_map(|e| if let PhoneEvent::ApprovalRequested { id, .. } = e { Some(*id) } else { None }).unwrap();

    // Another computer can't, though its requests carry the same numbers; nor does a wrong number.
    let p = b.engine.cancel(first).unwrap();
    assert!(!cancelled(&send(&mut phone, &mut b, p), id));
    let p = a.engine.cancel(first + 1).unwrap();
    assert!(!cancelled(&send(&mut phone, &mut a, p), id));

    let p = a.engine.cancel(first).unwrap();
    assert!(cancelled(&send(&mut phone, &mut a, p), id));
    assert!(phone.approve(id, "111111", 0, "A", false).is_err(), "approved a moment too late");
    assert!(codes(&a).is_empty());

    // The session goes on, and the phone is free for the next request.
    assert!(ask(&mut phone, &mut b, "https://b.example").is_some());
    assert!(alive(&mut phone, &mut a));
}

/// Windows doesn't tell the helper the packet size, so the phone does.
#[test]
fn the_phone_says_how_large_packets_can_be() {
    let [pk, ak] = keys();
    let icon = [7u8; 2800];
    let packets = |mtu: Option<usize>| {
        let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public()], "p");
        if let Some(m) = mtu {
            phone.set_mtu("a", m); // negotiated as the connection opens, before the session starts
        }
        let (mut a, _) = connect(&mut phone, &ak, &pk, "a");
        let (_, p) = a.engine.request_code_with_icon("https://github.com", None, Some(&icon)).unwrap();
        let n = p.len();
        assert!(p.iter().all(|p| p.len() <= 512));
        assert!(send(&mut phone, &mut a, p).iter().any(|e| matches!(e, PhoneEvent::ApprovalRequested { icon: Some(i), .. } if i[..] == icon)));
        n
    };
    assert_eq!([packets(None), packets(Some(247)), packets(Some(517))], [151, 12, 6]);
}

#[test]
fn a_packet_size_set_by_hand_stays() {
    let [pk, ak] = keys();
    let mut phone = PhoneEngine::new(pk.clone(), vec![ak.public()], "p");
    phone.set_mtu("a", 517);
    let mut a = Computer { engine: HelperEngine::new(ak, pk.public(), "h"), conn: "a", events: vec![] };
    a.engine.set_mtu(103);
    let m1 = a.engine.start().unwrap();
    send(&mut phone, &mut a, m1);
    let (_, p) = a.engine.request_code_with_icon("https://github.com", None, Some(&[7; 2800])).unwrap();
    assert_eq!(p.iter().map(Vec::len).max(), Some(100));
}
