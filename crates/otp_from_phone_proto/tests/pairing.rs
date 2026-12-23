//! Pairing (XXpsk3) and the reconnect (IK) that follows it.

use otp_from_phone_proto::helper::{HelperEngine, HelperEvent};
use otp_from_phone_proto::noise::Keypair;
use otp_from_phone_proto::pairing::Offer;
use otp_from_phone_proto::phone::{PhoneEngine, PhoneEvent};

const C: &str = "conn"; // the BLE connection these tests use

/// Pump packets both ways until the link is quiet.
fn run(
    helper: &mut HelperEngine,
    phone: &mut PhoneEngine,
    first: Vec<Vec<u8>>,
) -> (Vec<HelperEvent>, Vec<PhoneEvent>) {
    let (mut hev, mut pev) = (vec![], vec![]);
    let mut to_phone = first;
    let mut to_helper: Vec<Vec<u8>> = vec![];
    loop {
        for p in to_phone.drain(..) {
            let o = phone.on_packet(C, &p);
            to_helper.extend(o.send);
            pev.extend(o.events);
        }
        if to_helper.is_empty() {
            break;
        }
        for p in to_helper.drain(..) {
            let o = helper.on_packet(&p);
            to_phone.extend(o.send);
            hev.extend(o.events);
        }
        if to_phone.is_empty() {
            break;
        }
    }
    (hev, pev)
}

struct World {
    hk: Keypair,
    pk: Keypair,
}

impl World {
    fn new() -> Self {
        Self { hk: Keypair::generate().unwrap(), pk: Keypair::generate().unwrap() }
    }
    fn phone(&self) -> PhoneEngine {
        // A fresh phone knows no helpers.
        PhoneEngine::new(self.pk.clone(), vec![], "phone")
    }
    fn pairing_helper(&self, psk: [u8; 32]) -> HelperEngine {
        HelperEngine::new_pairing(self.hk.clone(), psk, "helper")
    }
    fn paired_helper(&self) -> HelperEngine {
        HelperEngine::new(self.hk.clone(), self.pk.public(), "helper")
    }
}

#[test]
fn pair_then_reconnect_with_ik_at_every_mtu() {
    for mtu in [None, Some(64), Some(247)] {
        let w = World::new();
        let offer = Offer::generate("laptop").unwrap();
        let mut phone = w.phone();
        let mut helper = w.pairing_helper(offer.psk);
        if let Some(m) = mtu {
            phone.set_mtu(C, m);
            helper.set_mtu(m);
        }
        phone.begin_pairing(offer.psk);
        assert!(phone.is_pairing());

        let first = helper.start().unwrap();
        let (hev, pev) = run(&mut helper, &mut phone, first);
        assert!(hev.contains(&HelperEvent::Paired { phone: w.pk.public() }), "{mtu:?}");
        assert!(pev.contains(&PhoneEvent::Paired { helper: w.hk.public() }));
        assert!(helper.is_ready() && phone.is_ready(C));
        assert!(!phone.is_pairing(), "pairing mode must end on success");
        // The paired session is already usable.
        assert!(pev.iter().any(|e| matches!(e, PhoneEvent::Hello { .. })));

        // Reconnect later: normal IK handshake with the keys learned during pairing.
        phone.disconnected(C);
        let mut helper2 = w.paired_helper();
        if let Some(m) = mtu {
            helper2.set_mtu(m);
        }
        let first = helper2.start().unwrap();
        let (hev, pev) = run(&mut helper2, &mut phone, first);
        assert!(hev.contains(&HelperEvent::Ready), "{mtu:?}");
        assert!(pev.contains(&PhoneEvent::SessionOpened { helper: w.hk.public() }));

        let (_, p) = helper2.request_code("https://example.com", None).unwrap();
        let (_, pev) = run(&mut helper2, &mut phone, p);
        assert!(pev.iter().any(|e| matches!(e, PhoneEvent::ApprovalRequested { .. })));
    }
}

#[test]
fn unpaired_phone_refuses_ik_when_not_in_pairing_mode() {
    let w = World::new();
    let mut phone = w.phone(); // knows nobody
    let mut helper = w.paired_helper();
    let first = helper.start().unwrap();
    let (hev, pev) = run(&mut helper, &mut phone, first);
    assert!(hev.is_empty(), "phone must be silent");
    assert!(pev.contains(&PhoneEvent::UnknownHelperRejected { helper: w.hk.public() }));
    assert!(!phone.is_ready(C));
}

#[test]
fn wrong_psk_three_strikes_then_pairing_closes() {
    let w = World::new();
    let real = Offer::generate("laptop").unwrap();
    let mut phone = w.phone();
    phone.begin_pairing(real.psk);

    for attempt in 1..=3u8 {
        let mut helper = w.pairing_helper([9u8; 32]); // attacker/typo: wrong PSK
        let first = helper.start().unwrap();
        let (hev, pev) = run(&mut helper, &mut phone, first);
        assert!(!phone.is_ready(C));
        assert!(pev.contains(&PhoneEvent::PairingAttemptFailed { remaining: 3 - attempt }), "attempt {attempt}");
        assert!(pev.iter().any(|e| matches!(e, PhoneEvent::ChannelError(_))));
        // The helper may think its handshake finished, but must never report Paired: the phone
        // rejected message 3 and stays silent, so there is no confirmation to wait for.
        assert!(!hev.iter().any(|e| matches!(e, HelperEvent::Paired { .. })), "must not persist a key");
        phone.disconnected(C); // the host drops the connection after each failure
    }
    assert!(!phone.is_pairing(), "closed after 3 failures");

    // The right PSK no longer works until the user starts pairing again.
    let mut helper = w.pairing_helper(real.psk);
    let first = helper.start().unwrap();
    let (_, _pev) = run(&mut helper, &mut phone, first);
    assert!(!phone.is_ready(C));
}

#[test]
fn failed_attempts_do_not_stop_a_correct_one_inside_the_budget() {
    let w = World::new();
    let real = Offer::generate("laptop").unwrap();
    let mut phone = w.phone();
    phone.begin_pairing(real.psk);
    let mut bad = w.pairing_helper([1u8; 32]);
    let first = bad.start().unwrap();
    run(&mut bad, &mut phone, first);
    phone.disconnected(C);
    let mut good = w.pairing_helper(real.psk);
    let first = good.start().unwrap();
    let (hev, _) = run(&mut good, &mut phone, first);
    assert!(hev.contains(&HelperEvent::Paired { phone: w.pk.public() }));
}

#[test]
fn psk_is_single_use() {
    let w = World::new();
    let offer = Offer::generate("laptop").unwrap();
    let mut phone = w.phone();
    phone.begin_pairing(offer.psk);
    let mut helper = w.pairing_helper(offer.psk);
    let first = helper.start().unwrap();
    run(&mut helper, &mut phone, first);
    assert!(phone.is_ready(C));

    // A second laptop replays the same QR secret afterwards.
    phone.disconnected(C);
    let other = Keypair::generate().unwrap();
    let mut thief = HelperEngine::new_pairing(other, offer.psk, "thief");
    let first = thief.start().unwrap();
    let (hev, _) = run(&mut thief, &mut phone, first);
    assert!(!phone.is_ready(C));
    assert!(!hev.iter().any(|e| matches!(e, HelperEvent::Paired { .. })));
}

#[test]
fn expiry_cancels_pairing() {
    let w = World::new();
    let offer = Offer::generate("laptop").unwrap();
    let mut phone = w.phone();
    phone.begin_pairing(offer.psk);
    phone.cancel_pairing(); // the host's 120 s timer
    assert!(!phone.is_pairing());
    let mut helper = w.pairing_helper(offer.psk);
    let first = helper.start().unwrap();
    let (hev, _) = run(&mut helper, &mut phone, first);
    assert!(!phone.is_ready(C));
    assert!(!hev.iter().any(|e| matches!(e, HelperEvent::Paired { .. })));
}

#[test]
fn paired_helper_connecting_during_pairing_mode_is_not_a_failed_attempt() {
    // Phone is already paired with `w.hk`, then the user opens pairing mode for another laptop.
    let w = World::new();
    let offer = Offer::generate("second laptop").unwrap();
    let mut phone = PhoneEngine::new(w.pk.clone(), vec![w.hk.public()], "phone");
    phone.begin_pairing(offer.psk);

    // The already-paired laptop reconnects with IK in the meantime.
    let mut old = w.paired_helper();
    let first = old.start().unwrap();
    let (_, pev) = run(&mut old, &mut phone, first);
    assert!(!phone.is_ready(C));
    assert!(!pev.iter().any(|e| matches!(e, PhoneEvent::PairingAttemptFailed { .. })));
    phone.disconnected(C);

    // Pairing the second laptop still works, with its full budget intact.
    let w2 = Keypair::generate().unwrap();
    let mut new_helper = HelperEngine::new_pairing(w2.clone(), offer.psk, "second");
    let first = new_helper.start().unwrap();
    let (hev, _) = run(&mut new_helper, &mut phone, first);
    assert!(hev.contains(&HelperEvent::Paired { phone: w.pk.public() }));
}

#[test]
fn unpair_removes_the_key_so_ik_is_refused_afterwards() {
    let w = World::new();
    let offer = Offer::generate("laptop").unwrap();
    let mut phone = w.phone();
    phone.begin_pairing(offer.psk);
    let mut helper = w.pairing_helper(offer.psk);
    let first = helper.start().unwrap();
    run(&mut helper, &mut phone, first);

    let p = helper.unpair().unwrap();
    let (_, pev) = run(&mut helper, &mut phone, p);
    assert!(pev.contains(&PhoneEvent::Unpaired { helper: w.hk.public() }));

    let mut again = w.paired_helper();
    let first = again.start().unwrap();
    let (hev, pev) = run(&mut again, &mut phone, first);
    assert!(hev.is_empty());
    assert!(pev.contains(&PhoneEvent::UnknownHelperRejected { helper: w.hk.public() }));
}

#[test]
fn begin_pairing_drops_the_current_session() {
    let w = World::new();
    let mut phone = PhoneEngine::new(w.pk.clone(), vec![w.hk.public()], "phone");
    let mut helper = w.paired_helper();
    let first = helper.start().unwrap();
    run(&mut helper, &mut phone, first);
    assert!(phone.is_ready(C));
    phone.begin_pairing([5u8; 32]);
    assert!(!phone.is_ready(C));
}
