//! Finding *our* phone. Every phone running the app advertises the same service and no identity
//! (PROTOCOL.md section 3), so only the handshake tells ours from a colleague's: try the phones in
//! range one by one, those that haven't failed first.
//!
//! Only phones heard in the current scan count. The Bluetooth library also lists every phone it ever
//! saw, and Android changes a phone's address every few minutes: one that went out of reach before
//! it was connected stays on that list under an address that will never answer again.

use crate::{ms, SERVICE};
use anyhow::{anyhow, Result};
use btleplug::api::{Central, CentralEvent, Peripheral as _, ScanFilter};
use btleplug::platform::{Adapter, Peripheral, PeripheralId};
use futures::StreamExt;
use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::time::{Duration, Instant};

/// Listen this long for a phone that hasn't failed before going back to one that has. The app
/// advertises at least about once a second (GattService.kt).
const SETTLE: Duration = Duration::from_secs(3);
/// Forget a failure after this: by then the phone goes by another address.
const FORGET: Duration = Duration::from_secs(15 * 60);
/// Don't start on another phone this long into one [`reach`].
const KEEP_TRYING: Duration = Duration::from_secs(40);

/// Phones that didn't work out (not ours, or out of reach), and when.
pub struct Failures<K = PeripheralId>(HashMap<K, Instant>);

impl<K> Default for Failures<K> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<K: Eq + Hash> Failures<K> {
    fn record(&mut self, phone: K, worked: bool, now: Instant) {
        self.0.retain(|_, at| now.duration_since(*at) < FORGET);
        if worked {
            self.0.remove(&phone);
        } else {
            self.0.insert(phone, now);
        }
    }

    /// Which of the phones heard so far to try, or `None` to keep listening. A phone that failed is
    /// never ruled out (ours may just have been out of reach), only tried after the others.
    fn choose<'a>(&self, heard: &'a [K], listened: Duration) -> Option<&'a K> {
        heard.iter().find(|p| !self.0.contains_key(p)).or_else(|| {
            let least_recent = heard.iter().min_by_key(|p| self.0.get(p));
            least_recent.filter(|_| listened >= SETTLE)
        })
    }
}

/// Find phones and run `session` on each until it works on one: that is ours. Fails with the last
/// phone's error once every phone in range has been tried.
pub async fn reach<T, F: Future<Output = Result<T>>>(
    adapter: &Adapter,
    failures: &mut Failures,
    scan_for: Duration,
    mut session: impl FnMut(Peripheral) -> F,
) -> Result<T> {
    let start = Instant::now();
    let mut tried: Vec<PeripheralId> = Vec::new();
    let mut last_error = None;
    loop {
        let wait = if tried.is_empty() { scan_for } else { SETTLE + Duration::from_millis(500) };
        let phone = match (find(adapter, failures, wait).await, last_error.take()) {
            (Ok(p), Some(e)) if tried.contains(&p.id()) => return Err(e),
            (Ok(p), _) => p,
            (Err(_), Some(e)) | (Err(e), None) => return Err(e),
        };
        let id = phone.id();
        let r = session(phone.clone()).await;
        failures.record(id.clone(), r.is_ok(), Instant::now());
        if r.is_err() {
            let _ = phone.disconnect().await; // don't stay connected to someone else's phone
        }
        match r {
            Err(e) if start.elapsed() < KEEP_TRYING => {
                logln!("  that phone didn't work ({e:#}); looking for another");
                tried.push(id);
                last_error = Some(e);
            }
            done => return done,
        }
    }
}

async fn find(adapter: &Adapter, failures: &Failures, timeout: Duration) -> Result<Peripheral> {
    let mut events = adapter.events().await?; // before the scan, so nothing it hears is missed
    adapter.start_scan(ScanFilter { services: vec![SERVICE] }).await?;
    let start = Instant::now();
    let mut heard = Vec::new();
    let found = loop {
        if let Some(id) = failures.choose(&heard, start.elapsed()) {
            break adapter.peripheral(id).await.map_err(Into::into);
        }
        if start.elapsed() > timeout {
            break Err(anyhow!("phone not found within {timeout:?}: is the app running, advertising, Bluetooth on?"));
        }
        // Wake up regularly even if it's quiet, for the two checks above.
        match tokio::time::timeout(Duration::from_millis(100), events.next()).await {
            Ok(Some(
                CentralEvent::DeviceDiscovered(id)
                | CentralEvent::DeviceUpdated(id)
                | CentralEvent::ServicesAdvertisement { id, .. },
            )) if !heard.contains(&id) && advertises(adapter, &id).await => heard.push(id),
            Ok(None) => break Err(anyhow!("Bluetooth stopped reporting")),
            _ => {}
        }
    };
    let _ = adapter.stop_scan().await;
    if found.is_ok() {
        logln!("  phone found in {} ms", ms(start.elapsed()));
    }
    found
}

/// Whether `id` is a phone running the app. (Not every platform filters the scan by service.)
async fn advertises(adapter: &Adapter, id: &PeripheralId) -> bool {
    let Ok(p) = adapter.peripheral(id).await else { return false };
    matches!(p.properties().await, Ok(Some(props)) if props.services.contains(&SERVICE))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Duration = Duration::ZERO;

    #[test]
    fn a_phone_without_failures_is_tried_at_once() {
        let f = Failures::default();
        assert_eq!(f.choose(&[], SETTLE), None);
        assert_eq!(f.choose(&["mine"], NOW), Some(&"mine"));
    }

    /// Two people with the app in one room: the colleague's phone fails the handshake.
    #[test]
    fn someone_elses_phone_is_tried_once_then_ours() {
        let (mut f, t) = (Failures::default(), Instant::now());
        let heard = ["theirs", "mine"];
        assert_eq!(f.choose(&heard, NOW), Some(&"theirs"));
        f.record("theirs", false, t);
        assert_eq!(f.choose(&heard, NOW), Some(&"mine"));
        f.record("mine", true, t);
        assert_eq!(f.choose(&heard, NOW), Some(&"mine"), "still ours next time");
        assert_eq!(f.choose(&["theirs"], NOW), None, "wait for ours before going back to theirs");
    }

    /// Ours can fail too (out of reach for a moment), so failing must not rule a phone out.
    #[test]
    fn failed_phones_take_turns() {
        let (mut f, t) = (Failures::default(), Instant::now());
        f.record("a", false, t);
        f.record("b", false, t + Duration::from_secs(1));
        assert_eq!(f.choose(&["b", "a"], SETTLE), Some(&"a"));
        f.record("a", false, t + Duration::from_secs(2));
        assert_eq!(f.choose(&["b", "a"], SETTLE), Some(&"b"));
        assert_eq!(f.choose(&["b", "a"], SETTLE / 2), None);
    }

    /// The phone's address changed after a failed connection: only the new one is on the air.
    #[test]
    fn an_old_address_never_hides_the_new_one() {
        let (mut f, t) = (Failures::default(), Instant::now());
        f.record("old address", false, t);
        assert_eq!(f.choose(&["new address"], NOW), Some(&"new address"));
    }

    #[test]
    fn failures_are_forgotten() {
        let (mut f, t) = (Failures::default(), Instant::now());
        f.record("a", false, t);
        f.record("b", false, t + FORGET);
        assert_eq!(f.choose(&["a", "b"], NOW), Some(&"a"));
        assert_eq!(f.0.len(), 1);
    }
}
