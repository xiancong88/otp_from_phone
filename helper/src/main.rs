//! OTP-over-BLE helper (laptop side).
//!
//!   otp_from_phone_helper pair [--name NAME] [--light-terminal]   pair with a phone (shows a QR code)
//!   otp_from_phone_helper status                                  show pairing state
//!   otp_from_phone_helper unpair                                  tell the phone, then forget it
//!   otp_from_phone_helper [--mtu N] [--repeat N] [--ping] [--idle SECS [--keepalive]] [https://site]
//!                                                         ask the phone for a code (milestone-1 flow)
//!   otp_from_phone_helper daemon [--mtu N]                        hold the phone link open for the extension
//!                                                         (the extension's first click starts it)
//!   otp_from_phone_helper stop                                    stop the daemon
//!   otp_from_phone_helper start                                   start the daemon if it isn't running
//!   otp_from_phone_helper autostart on|off                        start the daemon at Windows sign-in
//!   otp_from_phone_helper setup                                   install helper + extension, register the host
//!   otp_from_phone_helper install-host [--extension-id ID] [--browser chrome|edge|chromium]
//!                                                         register this executable where it is
//!   otp_from_phone_helper uninstall-host [--browser chrome|edge|chromium]   undo install-host
//!   otp_from_phone_helper chrome-extension://ID/ ...              (Chrome starts this) native-messaging shim
//!
//! Keys live in %APPDATA%\otp_from_phone (see store.rs). Nothing here uses the old fixed dev keys.

/// A line for daemon.log (and the terminal) with the time of day (UTC) in front, so the steps of
/// a connection can be timed from the log.
macro_rules! logln {
    ($($t:tt)*) => { println!("{} {}", $crate::clock(), format_args!($($t)*)) };
}

mod daemon;
mod ipc;
mod nmhost;
mod scan;
mod store;

use anyhow::{anyhow, bail, Context, Result};
use btleplug::api::{Characteristic, Manager as _, Peripheral as _, ValueNotification, WriteType};
use btleplug::platform::{Manager, Peripheral};
use futures::{Stream, StreamExt};
use otp_from_phone_proto::helper::{HelperEngine, HelperEvent};
use otp_from_phone_proto::msg::ErrorCode;
use otp_from_phone_proto::noise::{Keypair, PublicKey};
use otp_from_phone_proto::pairing::Offer;
use scan::{reach, Failures};
use store::{fingerprint, Store};
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};
use uuid::{uuid, Uuid};

const SERVICE: Uuid = uuid!("7d2a0001-5a1b-4c3e-9f10-0a1b2c3d4e5f");
/// helper -> phone, Write (with response)
const REQ: Uuid = uuid!("7d2a0002-5a1b-4c3e-9f10-0a1b2c3d4e5f");
/// phone -> helper, Notify
const RSP: Uuid = uuid!("7d2a0003-5a1b-4c3e-9f10-0a1b2c3d4e5f");

/// How long the user gets to approve on the phone (protocol: phone times out at 60 s).
const APPROVAL_WAIT: Duration = Duration::from_secs(70);
/// Pause between pairing attempts, on top of the time the scan takes.
const PAIRING_RETRY: Duration = Duration::from_millis(500);

fn ms(d: Duration) -> u128 {
    d.as_millis()
}

/// Time of day, UTC, to the millisecond: "14:03:07.215Z".
fn clock() -> String {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
    let d = ms % 86_400_000;
    format!("{:02}:{:02}:{:02}.{:03}Z", d / 3_600_000, d / 60_000 % 60, d / 1000 % 60, d % 1000)
}

struct Session {
    peripheral: Peripheral,
    req: Characteristic,
    notifications: Pin<Box<dyn Stream<Item = ValueNotification> + Send>>,
    engine: HelperEngine,
}

impl Session {
    async fn write_all(&self, packets: Vec<Vec<u8>>) -> Result<()> {
        for p in packets {
            self.peripheral
                .write(&self.req, &p, WriteType::WithResponse)
                .await
                .context("write to REQ")?;
        }
        Ok(())
    }

    /// Wait for the next batch of events (a notification may complete no message yet).
    async fn next_events(&mut self, timeout: Duration) -> Result<Vec<HelperEvent>> {
        let events = self.next_events_until(timeout, &mut std::future::pending()).await?;
        Ok(events.expect("pending() never ends the wait"))
    }

    /// The same, or `None` once `stop` completes. That ends only the wait for the phone, never a write:
    /// half a message would leave the two ends of the encrypted channel out of step.
    async fn next_events_until(
        &mut self,
        timeout: Duration,
        stop: &mut (impl Future<Output = ()> + Unpin),
    ) -> Result<Option<Vec<HelperEvent>>> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let n = tokio::select! {
                n = tokio::time::timeout(left, self.notifications.next()) => n,
                _ = &mut *stop => return Ok(None),
            };
            let n = n
                .map_err(|_| anyhow!("timed out after {timeout:?}"))?
                .ok_or_else(|| anyhow!("notification stream ended (link dropped?)"))?;
            if n.uuid != RSP {
                continue;
            }
            let out = self.engine.on_packet(&n.value);
            self.write_all(out.send).await?;
            if !out.events.is_empty() {
                return Ok(Some(out.events));
            }
        }
    }
}

async fn open_gatt(phone: Peripheral, mut engine: HelperEngine, mtu: Option<usize>) -> Result<Session> {
    let t = Instant::now();
    // Windows can keep a previous attempt's connection half-open; start each attempt clean.
    if phone.is_connected().await.unwrap_or(false) {
        let _ = phone.disconnect().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let t_connect = Instant::now();
    phone.connect().await.context("connect")?;
    let t_discover = Instant::now();
    phone.discover_services().await.context("discover_services")?;
    let t_subscribe = Instant::now();
    let chars = phone.characteristics();
    let req = chars.iter().find(|c| c.uuid == REQ).context("REQ characteristic missing")?.clone();
    let rsp = chars.iter().find(|c| c.uuid == RSP).context("RSP characteristic missing")?.clone();
    phone.subscribe(&rsp).await.context("subscribe RSP")?;
    let notifications = phone.notifications().await?;
    logln!(
        "  GATT ready in {} ms (connect {} ms, services {} ms, subscribe {} ms)",
        ms(t.elapsed()),
        ms(t_discover - t_connect),
        ms(t_subscribe - t_discover),
        ms(t_subscribe.elapsed()),
    );
    if let Some(m) = mtu {
        engine.set_mtu(m);
    }
    Ok(Session { peripheral: phone, req, notifications, engine })
}

/// Normal reconnect: `Noise_IK` with the stored phone key, then `hello`.
async fn connect(phone: Peripheral, keys: Keypair, phone_key: PublicKey, mtu: Option<usize>) -> Result<Session> {
    let engine = HelperEngine::new(keys, phone_key, env!("CARGO_PKG_VERSION"));
    let mut s = open_gatt(phone, engine, mtu).await?;
    let t = Instant::now();
    let m1 = s.engine.start()?;
    s.write_all(m1).await?;
    let mut ready = false;
    let mut hello = None;
    while hello.is_none() {
        for ev in s.next_events(Duration::from_secs(10)).await.context("handshake (is this phone still paired with this laptop?)")? {
            match ev {
                HelperEvent::Ready => ready = true,
                HelperEvent::Hello { app } => hello = Some(app),
                HelperEvent::ChannelError(e) => bail!("handshake failed: {e}"),
                other => println!("  (unexpected during handshake: {other:?})"),
            }
        }
    }
    logln!(
        "  Noise IK + hello in {} ms (ready={ready}); phone app version {}",
        ms(t.elapsed()),
        hello.unwrap_or_default()
    );
    Ok(s)
}

/// One pairing attempt: `Noise_XXpsk3` with the offer's PSK. Succeeds only when the phone has
/// confirmed (its first authenticated reply), never on our own belief that the handshake finished.
async fn try_pair(phone: Peripheral, keys: Keypair, offer: &Offer, mtu: Option<usize>) -> Result<PublicKey> {
    let engine = HelperEngine::new_pairing(keys, offer.psk, env!("CARGO_PKG_VERSION"));
    let mut s = open_gatt(phone, engine, mtu).await?;
    let result = async {
        let m1 = s.engine.start()?;
        s.write_all(m1).await?;
        loop {
            for ev in s.next_events(Duration::from_secs(10)).await.context(
                "no confirmation from the phone (it rejected the code, or is not in pairing mode)",
            )? {
                match ev {
                    HelperEvent::Paired { phone } => return Ok(phone),
                    HelperEvent::ChannelError(e) => bail!("pairing failed: {e}"),
                    _ => {}
                }
            }
        }
    }
    .await;
    let _ = s.peripheral.disconnect().await;
    result
}

fn print_qr(uri: &str, light_terminal: bool) -> Result<()> {
    use qrcode::render::unicode::Dense1x2;
    let code = qrcode::QrCode::new(uri.as_bytes()).context("QR encode")?;
    // Dark terminals need the polarity flipped so the code reads as dark modules on a light field.
    let (dark, light) = if light_terminal { (Dense1x2::Dark, Dense1x2::Light) } else { (Dense1x2::Light, Dense1x2::Dark) };
    let art = code.render::<Dense1x2>().dark_color(dark).light_color(light).quiet_zone(true).build();
    println!("{art}");
    Ok(())
}

/// The pairing QR code as an SVG image, for the extension's setup page (dark on white, scannable
/// in either theme).
fn qr_svg(uri: &str) -> Result<String> {
    use qrcode::render::svg;
    let code = qrcode::QrCode::new(uri.as_bytes()).context("QR encode")?;
    Ok(code.render::<svg::Color>().min_dimensions(240, 240).quiet_zone(true).build())
}

fn computer_name() -> String {
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "My laptop".into())
}

async fn cmd_pair(name: Option<String>, light_terminal: bool, mtu: Option<usize>) -> Result<()> {
    let store = Store::open()?;
    if let Some(k) = store.phone()? {
        bail!("already paired with phone {}. Run `otp_from_phone_helper unpair` first to pair a different phone.", fingerprint(&k));
    }
    let keys = store.identity()?;
    let offer = Offer::generate(&name.unwrap_or_else(computer_name))?;
    let expires = Instant::now() + Duration::from_secs(otp_from_phone_proto::pairing::OFFER_TTL_SECS);

    println!("\nPairing code for \"{}\" (valid {} s, single use):\n", offer.name, otp_from_phone_proto::pairing::OFFER_TTL_SECS);
    print_qr(&offer.to_uri(), light_terminal)?;
    println!("Or paste this into the phone app:\n  {}\n", offer.to_uri());
    println!("On the phone: tap \"Pair with a computer\", scan the code, and confirm.");
    println!("This connects by itself once the phone is ready.");

    let adapter = Manager::new().await?.adapters().await?.into_iter().next().context("no Bluetooth adapter found")?;
    let mut first = true;
    let mut failures = Failures::default();
    loop {
        if !first {
            tokio::time::sleep(PAIRING_RETRY).await;
        }
        first = false;
        let left = expires.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("the pairing code expired. Run `otp_from_phone_helper pair` again for a new one.");
        }
        println!("Waiting for the phone ({} s left)...", left.as_secs());
        // Until the phone has scanned the code and opened pairing mode, attempts fail harmlessly.
        let attempt = reach(&adapter, &mut failures, left.min(Duration::from_secs(15)), |phone| {
            try_pair(phone, keys.clone(), &offer, mtu)
        })
        .await;
        match attempt {
            Ok(phone_key) => {
                store.save_phone(&phone_key)?;
                println!("\nPAIRED. Phone key fingerprint: {}", fingerprint(&phone_key));
                println!("Laptop key fingerprint (the phone log shows the same): {}", fingerprint(&keys.public()));
                println!("Saved in {}", store.path().display());
                return Ok(());
            }
            Err(e) => println!("  not yet: {e:#}"),
        }
    }
}

fn cmd_status() -> Result<()> {
    let store = Store::open()?;
    println!("config dir: {}", store.path().display());
    println!("laptop key: {}", fingerprint(&store.identity()?.public()));
    match store.phone()? {
        Some(k) => println!("paired phone: {}", fingerprint(&k)),
        None => println!("paired phone: none (run `otp_from_phone_helper pair`)"),
    }
    Ok(())
}

async fn cmd_unpair(mtu: Option<usize>) -> Result<()> {
    let store = Store::open()?;
    let phone_key = store.phone()?.context("not paired with any phone")?;
    let keys = store.identity()?;
    let adapter = Manager::new().await?.adapters().await?.into_iter().next().context("no Bluetooth adapter found")?;
    let told_phone = async {
        let mut s = reach(&adapter, &mut Failures::default(), Duration::from_secs(15), |phone| {
            connect(phone, keys.clone(), phone_key, mtu)
        })
        .await?;
        let p = s.engine.unpair()?;
        s.write_all(p).await?;
        let _ = s.peripheral.disconnect().await;
        anyhow::Ok(())
    }
    .await;
    store.forget_phone()?;
    match told_phone {
        Ok(()) => println!("Unpaired. The phone has removed this laptop."),
        Err(e) => println!(
            "Removed locally, but could not reach the phone ({e:#}).\nRemove this laptop in the phone app's paired list too."
        ),
    }
    Ok(())
}

/// Sit on the connection for `secs`, reporting if it drops. Optionally ping every 30 s.
async fn idle(s: &mut Session, secs: u64, keepalive: bool) -> Result<()> {
    println!("Idle for {secs} s (keepalive: {keepalive}). Lock the phone now.");
    let start = Instant::now();
    let deadline = start + Duration::from_secs(secs);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let wait = if keepalive { left.min(Duration::from_secs(30)) } else { left };
        match s.next_events(wait).await {
            Ok(evs) => {
                for ev in evs {
                    println!("  [{} s] {ev:?}", start.elapsed().as_secs());
                }
            }
            Err(e) if e.to_string().contains("timed out") => {
                if keepalive && Instant::now() < deadline {
                    let (_, p) = s.engine.ping()?;
                    if let Err(e) = s.write_all(p).await {
                        bail!("LINK DROPPED at {} s (ping write failed: {e:#})", start.elapsed().as_secs());
                    }
                }
            }
            Err(e) => bail!("LINK DROPPED at {} s: {e:#}", start.elapsed().as_secs()),
        }
    }
    // Final liveness check: is the session still usable after the idle?
    let (id, p) = s.engine.ping()?;
    let t = Instant::now();
    s.write_all(p).await.map_err(|e| anyhow!("LINK DEAD after {secs} s idle (write failed): {e:#}"))?;
    for ev in s.next_events(Duration::from_secs(5)).await.map_err(|e| anyhow!("LINK DEAD after {secs} s idle: {e:#}"))? {
        println!("  link alive after {secs} s idle: ping {id} -> {ev:?} in {} ms", ms(t.elapsed()));
    }
    Ok(())
}

/// What the phone answered to a `get_code`. Link failures are the `Err` of [`get_code`] instead.
#[derive(Debug)]
enum CodeOutcome {
    Code { code: String, label: String, valid_until: u64, multi: bool },
    Refused { code: ErrorCode, message: Option<String> },
    /// Whoever asked is gone; the phone was told to stop asking the user.
    GivenUp,
}

/// Ask for a code and wait for the user to approve on the phone, or until `given_up` completes. `Err`
/// means the link is unusable.
async fn get_code(
    s: &mut Session,
    origin: &str,
    username: Option<&str>,
    icon: Option<&[u8]>,
    mut given_up: impl Future<Output = ()> + Unpin,
) -> Result<CodeOutcome> {
    let (id, packets) = s.engine.request_code_with_icon(origin, username, icon)?;
    s.write_all(packets).await?;
    logln!("  get_code id={id} for {origin} sent; approve on the phone (notification -> tap -> fingerprint)...");
    loop {
        let Some(events) = s.next_events_until(APPROVAL_WAIT, &mut given_up).await? else {
            let p = s.engine.cancel(id)?;
            s.write_all(p).await?;
            return Ok(CodeOutcome::GivenUp);
        };
        for ev in events {
            match ev {
                HelperEvent::Code { id: rid, code, label, valid_until, multi } if rid == id => {
                    return Ok(CodeOutcome::Code { code, label, valid_until, multi })
                }
                HelperEvent::Error { id: rid, code, message } if rid == id => {
                    return Ok(CodeOutcome::Refused { code, message })
                }
                HelperEvent::ChannelError(e) => bail!("channel error: {e}"),
                HelperEvent::Unpaired => return Err(daemon::PhoneUnpaired.into()),
                // The answer to an earlier request, given up just before it came. Never print the code.
                HelperEvent::Code { id: rid, .. } => println!("  (a code for request {rid} came too late: ignored)"),
                other => println!("  (event: {other:?})"),
            }
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Chrome starts a native-messaging host with the caller's origin as the first argument. In that
    // mode stdout is the message channel, so nothing may be printed before handing over.
    if args.first().is_some_and(|a| a.starts_with("chrome-extension://")) {
        return nmhost::run_shim();
    }
    let sub = match args.first().map(String::as_str) {
        Some(c @ ("pair" | "status" | "unpair" | "daemon" | "install-host" | "stop" | "setup" | "start" | "autostart" | "uninstall-host")) => {
            let c = c.to_string();
            args.remove(0);
            Some(c)
        }
        _ => None,
    };

    let (mut mtu, mut repeat, mut do_ping, mut origin) = (None, 1u32, false, None::<String>);
    let (mut idle_secs, mut keepalive) = (None::<u64>, false);
    let (mut name, mut light_terminal) = (None::<String>, false);
    let (mut extension_id, mut browser) = (None::<String>, "chrome".to_string());
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--mtu" => mtu = Some(it.next().context("--mtu needs a value")?.parse()?),
            "--repeat" => repeat = it.next().context("--repeat needs a value")?.parse()?,
            "--ping" => do_ping = true,
            "--idle" => idle_secs = Some(it.next().context("--idle needs seconds")?.parse()?),
            "--keepalive" => keepalive = true,
            "--name" => name = Some(it.next().context("--name needs a value")?),
            "--light-terminal" => light_terminal = true,
            "--extension-id" => extension_id = Some(it.next().context("--extension-id needs a value")?),
            "--browser" => browser = it.next().context("--browser needs a value")?,
            o if !o.starts_with("--") => origin = Some(o.to_string()),
            o => bail!("unknown flag {o}"),
        }
    }

    match sub.as_deref() {
        Some("stop") => {
            match daemon::stop_running()? {
                true => println!("Stopped the daemon."),
                false => println!("No daemon was running."),
            }
            return Ok(());
        }
        Some("status" | "daemon" | "install-host" | "setup" | "start" | "autostart" | "uninstall-host") => {}
        // These need the Bluetooth link the daemon holds; the next click restarts it.
        _ => {
            if daemon::stop_running()? {
                println!("Stopped the background daemon (the extension restarts it on the next click).");
            }
        }
    }
    match sub.as_deref() {
        Some("pair") => return cmd_pair(name, light_terminal, mtu).await,
        Some("status") => return cmd_status(),
        Some("unpair") => return cmd_unpair(mtu).await,
        Some("daemon") => return daemon::run(mtu).await,
        Some("install-host") => return nmhost::install(extension_id.as_deref(), &browser),
        Some("uninstall-host") => return nmhost::uninstall(&browser),
        Some("setup") => return nmhost::setup(),
        Some("start") => return nmhost::start(),
        Some("autostart") => {
            return match origin.as_deref() {
                Some("on") => nmhost::autostart(true),
                Some("off") => nmhost::autostart(false),
                _ => bail!("usage: otp_from_phone_helper autostart on|off"),
            }
        }
        _ => {}
    }

    let origin = origin.unwrap_or_else(|| "https://example.com".into());
    let store = Store::open()?;
    let phone_key = store.phone()?.context("not paired with a phone yet. Run `otp_from_phone_helper pair` first.")?;
    let keys = store.identity()?;

    let adapter = Manager::new()
        .await?
        .adapters()
        .await?
        .into_iter()
        .next()
        .context("no Bluetooth adapter found")?;

    println!("Scanning for phone (service {SERVICE})...");
    let mut s = reach(&adapter, &mut Failures::default(), Duration::from_secs(20), |phone| {
        connect(phone, keys.clone(), phone_key, mtu)
    })
    .await?;

    if do_ping {
        let (id, p) = s.engine.ping()?;
        let t = Instant::now();
        s.write_all(p).await?;
        for ev in s.next_events(Duration::from_secs(5)).await? {
            println!("  ping {id}: {ev:?} in {} ms", ms(t.elapsed()));
        }
    }

    if let Some(secs) = idle_secs {
        if let Err(e) = idle(&mut s, secs, keepalive).await {
            println!("  IDLE TEST FAILED: {e:#}");
            let _ = s.peripheral.disconnect().await;
            return Ok(());
        }
    }

    for i in 1..=repeat {
        println!("Request {i}/{repeat} for {origin}");
        let sent = Instant::now();
        match get_code(&mut s, &origin, None, None, std::future::pending()).await {
            Ok(CodeOutcome::Code { code, label, valid_until, .. }) => println!(
                "  CODE {code} for \"{label}\" (valid until {valid_until}) after {} ms",
                ms(sent.elapsed())
            ),
            Ok(CodeOutcome::Refused { code, message }) => {
                println!("  FAILED: phone replied error {code:?} {message:?} after {} ms", ms(sent.elapsed()))
            }
            Ok(CodeOutcome::GivenUp) => {} // not without a `given_up`
            Err(e) => println!("  FAILED: {e:#}"),
        }
    }
    let _ = s.peripheral.disconnect().await;
    Ok(())
}
