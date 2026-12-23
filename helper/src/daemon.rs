//! `otp_from_phone_helper daemon`: keeps the phone link open and answers the native-messaging shim.
//!
//! Two halves joined by channels:
//! - the link task owns Bluetooth: before pairing it runs pairing for the extension's setup page;
//!   once paired it connects, pings every 30 s, reconnects with backoff (PROTOCOL.md section 9),
//!   and runs one `get_code` at a time;
//! - the local server accepts token-authenticated requests on 127.0.0.1 (see ipc.rs).

use crate::ipc::{self, error_reply, DaemonInfo, MAX_LINE};
use crate::scan::{reach, Failures};
use crate::store::{fingerprint, Store};
use crate::{connect, get_code, CodeOutcome, Session, RSP};
use anyhow::{bail, Context, Result};
use btleplug::api::{Manager as _, Peripheral as _};
use btleplug::platform::{Adapter, Manager};
use futures::StreamExt;
use otp_from_phone_proto::helper::HelperEvent;
use otp_from_phone_proto::noise::{Keypair, PublicKey};
use otp_from_phone_proto::pairing::{Offer, OFFER_TTL_SECS};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch, Notify, Semaphore};
use tokio::time::{sleep, sleep_until, timeout, Instant};

const PING_EVERY: Duration = Duration::from_secs(30);
const PONG_WAIT: Duration = Duration::from_secs(5);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Approval (70 s) plus a reconnect, if the link was down when the request came in.
const JOB_WAIT: Duration = Duration::from_secs(100);
/// A client must send its whole request line within this.
const READ_WAIT: Duration = Duration::from_secs(5);
/// Pairing commands are answered as soon as the link task picks them up.
const CMD_WAIT: Duration = Duration::from_secs(30);

/// The phone sent `unpair`: forget its key rather than reconnecting forever.
#[derive(Debug)]
pub struct PhoneUnpaired;

impl std::fmt::Display for PhoneUnpaired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the phone unpaired this laptop")
    }
}

impl std::error::Error for PhoneUnpaired {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    Connecting,
    Connected,
    Disconnected,
    NotPaired,
    /// A pairing code is out; waiting for the phone to scan it and connect.
    Pairing,
}

impl LinkState {
    fn as_str(self) -> &'static str {
        match self {
            LinkState::Connecting => "connecting",
            LinkState::Connected => "connected",
            LinkState::Disconnected => "disconnected",
            LinkState::NotPaired => "not_paired",
            LinkState::Pairing => "pairing",
        }
    }
}

/// What `status` reports: the state, and a sentence the setup page can show as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub state: LinkState,
    pub message: String,
}

impl Status {
    pub fn new(state: LinkState, message: impl Into<String>) -> Self {
        Self { state, message: message.into() }
    }
}

/// A request for the link task, which owns Bluetooth. Each carries where its answer goes.
pub enum Cmd {
    GetCode { origin: String, username: Option<String>, icon: Option<Vec<u8>>, reply: oneshot::Sender<Value> },
    PairBegin { reply: oneshot::Sender<Value> },
    PairCancel { reply: oneshot::Sender<Value> },
    Unpair { reply: oneshot::Sender<Value> },
}

fn already_paired() -> Value {
    error_reply("already_paired", "This computer is already paired with a phone. Forget it first to pair another.")
}

fn unpaired_reply(told_phone: bool) -> Value {
    json!({ "event": "unpaired", "told_phone": told_phone })
}

#[derive(Deserialize)]
struct Request {
    token: String,
    cmd: String,
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    username: Option<String>,
    /// The site's icon, base64 PNG (display only on the phone).
    #[serde(default)]
    icon: Option<String>,
}

/// Largest icon passed to the phone: keeps the request within one protocol message.
const MAX_ICON: usize = 3000;

fn decode_icon(b64: Option<&str>) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64?).ok()?;
    (bytes.len() <= MAX_ICON && bytes.starts_with(b"\x89PNG")).then_some(bytes)
}

#[derive(Clone)]
pub struct Server {
    token: Arc<str>,
    state: watch::Receiver<Status>,
    jobs: mpsc::Sender<Cmd>,
    /// One `get_code` at a time; the phone answers `busy` to a second one anyway.
    in_flight: Arc<Semaphore>,
    /// Signalled by the `shutdown` command (`otp_from_phone_helper stop`).
    stop: Arc<Notify>,
}

impl Server {
    pub fn new(token: &str, state: watch::Receiver<Status>, jobs: mpsc::Sender<Cmd>) -> Self {
        Self { token: token.into(), state, jobs, in_flight: Arc::new(Semaphore::new(1)), stop: Arc::new(Notify::new()) }
    }

    pub async fn serve(self, listener: TcpListener) {
        loop {
            match listener.accept().await {
                Ok((conn, _)) => {
                    let s = self.clone();
                    tokio::spawn(async move { s.handle_conn(conn).await });
                }
                Err(e) => {
                    logln!("[daemon] accept: {e}");
                    sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    async fn handle_conn(&self, conn: TcpStream) {
        let (mut conn, mut wr) = conn.into_split();
        let mut rd = BufReader::new((&mut conn).take(MAX_LINE));
        let mut line = String::new();
        // Slow, oversized or empty requests are dropped without an answer.
        match timeout(READ_WAIT, rd.read_line(&mut line)).await {
            Ok(Ok(n)) if n > 0 && line.ends_with('\n') => {}
            _ => return,
        }
        // The client sends nothing more, so if there is something to read, it hung up: Chrome closed
        // the shim because the tab is gone. Dropping the request tells the link task (`serve_job`).
        let reply = tokio::select! {
            reply = self.handle_line(&line) => reply,
            _ = conn.read_u8() => return,
        };
        let mut out = reply.to_string();
        out.push('\n');
        let _ = wr.write_all(out.as_bytes()).await;
    }

    async fn handle_line(&self, line: &str) -> Value {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return error_reply("malformed", "bad request");
        };
        if !ipc::token_eq(&req.token, &self.token) {
            return error_reply("unauthorized", "bad token");
        }
        match req.cmd.as_str() {
            "status" => {
                let s = self.state.borrow().clone();
                json!({ "event": "link", "state": s.state.as_str(), "message": s.message, "version": env!("CARGO_PKG_VERSION") })
            }
            "get_code" => self.get_code(req.origin, req.username, decode_icon(req.icon.as_deref())).await,
            "pair_begin" => {
                if !matches!(self.state.borrow().state, LinkState::NotPaired | LinkState::Pairing) {
                    return already_paired();
                }
                self.ask(|reply| Cmd::PairBegin { reply }, CMD_WAIT).await
            }
            "pair_cancel" => self.ask(|reply| Cmd::PairCancel { reply }, CMD_WAIT).await,
            "unpair" => self.ask(|reply| Cmd::Unpair { reply }, JOB_WAIT).await,
            "shutdown" => {
                self.stop.notify_one();
                json!({ "event": "stopping" })
            }
            other => error_reply("unsupported", format!("unknown cmd {other:?}")),
        }
    }

    async fn get_code(&self, origin: Option<String>, username: Option<String>, icon: Option<Vec<u8>>) -> Value {
        let Some(origin) = origin.filter(|o| o.starts_with("https://")) else {
            return error_reply("malformed", "origin must be https://");
        };
        let Ok(_permit) = self.in_flight.try_acquire() else {
            return error_reply("busy", "another request is waiting for approval on the phone");
        };
        logln!("[daemon] code request for {origin} (link: {:?})", self.state.borrow().state);
        self.ask(|reply| Cmd::GetCode { origin, username, icon, reply }, JOB_WAIT).await
    }

    /// Hand a command to the link task and wait for its answer.
    async fn ask(&self, make: impl FnOnce(oneshot::Sender<Value>) -> Cmd, wait: Duration) -> Value {
        let (reply, rx) = oneshot::channel();
        if self.jobs.send(make(reply)).await.is_err() {
            return error_reply("helper_error", "link task stopped");
        }
        match timeout(wait, rx).await {
            Ok(Ok(v)) => v,
            Ok(Err(_)) => error_reply("helper_error", "request dropped"),
            Err(_) => error_reply("timeout", "no answer in time"),
        }
    }
}

/// Events that may arrive while no request is outstanding.
fn idle_event(ev: HelperEvent) -> Result<()> {
    match ev {
        HelperEvent::ChannelError(e) => bail!("channel error: {e}"),
        HelperEvent::Unpaired => Err(PhoneUnpaired.into()),
        // For a request given up just before the answer came. Never log the code itself.
        HelperEvent::Code { id, .. } => {
            logln!("[daemon] a code for request {id} came too late: ignored");
            Ok(())
        }
        other => {
            logln!("[daemon] (event: {other:?})");
            Ok(())
        }
    }
}

async fn ping(s: &mut Session) -> Result<()> {
    let (id, p) = s.engine.ping()?;
    s.write_all(p).await.context("ping write failed")?;
    let deadline = Instant::now() + PONG_WAIT;
    loop {
        for ev in s.next_events(deadline.saturating_duration_since(Instant::now())).await.context("no pong")? {
            match ev {
                HelperEvent::Pong { id: r } if r == id => return Ok(()),
                other => idle_event(other)?,
            }
        }
    }
}

/// Run one `get_code` on the live session. `Err` means the session is unusable.
async fn serve_job(
    s: &mut Session,
    origin: String,
    username: Option<String>,
    icon: Option<Vec<u8>>,
    mut reply: oneshot::Sender<Value>,
) -> Result<()> {
    if reply.is_closed() {
        return Ok(()); // the caller gave up while we were reconnecting
    }
    let outcome = {
        let given_up = std::pin::pin!(reply.closed());
        get_code(s, &origin, username.as_deref(), icon.as_deref(), given_up).await
    };
    match outcome {
        Ok(CodeOutcome::GivenUp) => {
            logln!("[daemon] request for {origin} given up; told the phone");
            Ok(())
        }
        Ok(CodeOutcome::Code { code, label, valid_until, multi }) => {
            logln!("[daemon] code released for {origin}");
            // `site` (the registrable domain) lets the extension key what it remembers per site.
            let _ = reply.send(json!({
                "event": "code",
                "code": code,
                "label": label,
                "valid_until": valid_until,
                "multiple_accounts": multi,
                "site": otp_from_phone_proto::totp::registrable_domain(&origin),
            }));
            Ok(())
        }
        Ok(CodeOutcome::Refused { code, message }) => {
            logln!("[daemon] phone refused {origin}: {code:?}");
            let _ = reply.send(json!({ "event": "error", "code": code, "message": message }));
            Ok(())
        }
        Err(e) => {
            let code = if e.is::<PhoneUnpaired>() { "not_paired" } else { "link_lost" };
            let _ = reply.send(error_reply(code, format!("{e:#}")));
            Err(e)
        }
    }
}

/// Why a connected session ended without an error.
enum Hold {
    Shutdown,
    /// The user forgot the phone from this computer.
    Unpaired,
}

/// How a pairing round ended.
enum Pairing {
    Paired,
    /// A new `pair_begin` arrived: start over with a fresh code.
    Restart(oneshot::Sender<Value>),
    /// Expired or cancelled; the message is for the setup page.
    Ended(String),
    Shutdown,
}

/// The link task's state: everything it needs to reach the phone.
struct Link {
    store: Store,
    keys: Keypair,
    adapter: Adapter,
    mtu: Option<usize>,
    state: watch::Sender<Status>,
}

impl Link {
    fn set(&self, state: LinkState, message: impl Into<String>) {
        self.state.send_replace(Status::new(state, message));
    }

    /// Run until shutdown, moving between unpaired (waiting for pairing) and paired (holding the link).
    async fn run(&self, jobs: &mut mpsc::Receiver<Cmd>) -> Result<()> {
        loop {
            let keep_going = match self.store.phone()? {
                None => self.unpaired(jobs).await?,
                Some(phone_key) => self.paired(phone_key, jobs).await?,
            };
            if !keep_going {
                return Ok(());
            }
        }
    }

    /// No phone yet: answer requests, and run pairing when the extension asks for it.
    async fn unpaired(&self, jobs: &mut mpsc::Receiver<Cmd>) -> Result<bool> {
        if self.state.borrow().state != LinkState::NotPaired {
            self.set(LinkState::NotPaired, "Not paired with a phone yet.");
        }
        logln!("[daemon] not paired: waiting for pairing from the extension's setup page");
        loop {
            let Some(cmd) = jobs.recv().await else { return Ok(false) };
            match cmd {
                Cmd::GetCode { reply, .. } => {
                    let _ = reply.send(error_reply("not_paired", "Pair your phone first, on the extension's setup page."));
                }
                Cmd::PairCancel { reply } => {
                    let _ = reply.send(json!({ "event": "ok" }));
                }
                Cmd::Unpair { reply } => {
                    let _ = reply.send(unpaired_reply(false));
                }
                Cmd::PairBegin { reply } => {
                    let mut next = Some(reply);
                    while let Some(reply) = next.take() {
                        match self.pair(reply, jobs).await? {
                            Pairing::Paired => return Ok(true),
                            Pairing::Restart(r) => next = Some(r),
                            Pairing::Ended(msg) => self.set(LinkState::NotPaired, msg),
                            Pairing::Shutdown => return Ok(false),
                        }
                    }
                }
            }
        }
    }

    /// One pairing code: send it (with its QR image) to the caller, then keep trying the `XXpsk3`
    /// handshake until the phone, once it has scanned the code and opened pairing mode, accepts.
    /// Attempts before that fail harmlessly: a phone that is not in pairing mode ignores them.
    async fn pair(&self, reply: oneshot::Sender<Value>, jobs: &mut mpsc::Receiver<Cmd>) -> Result<Pairing> {
        let offer = Offer::generate(&crate::computer_name())?;
        let uri = offer.to_uri();
        let deadline = Instant::now() + Duration::from_secs(OFFER_TTL_SECS);
        let _ = reply.send(json!({
            "event": "pair_offer",
            "uri": uri,
            "name": offer.name,
            "svg": crate::qr_svg(&uri)?,
            "expires_in": OFFER_TTL_SECS,
        }));
        self.set(LinkState::Pairing, "Waiting for your phone: scan the code with OTP from phone and confirm.");
        logln!("[daemon] pairing code issued for \"{}\"", offer.name);

        let mut retry = false;
        let mut failures = Failures::default();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(Pairing::Ended("The pairing code expired. Start again for a new one.".into()));
            }
            let attempt = async {
                if retry {
                    sleep(crate::PAIRING_RETRY).await;
                }
                reach(&self.adapter, &mut failures, left.min(Duration::from_secs(15)), |phone| {
                    crate::try_pair(phone, self.keys.clone(), &offer, self.mtu)
                })
                .await
            };
            tokio::select! {
                r = attempt => match r {
                    Ok(phone_key) => {
                        self.store.save_phone(&phone_key)?;
                        let fp = fingerprint(&phone_key);
                        logln!("[daemon] PAIRED with phone {fp}");
                        self.set(LinkState::Connecting, format!("Paired with your phone ({fp}). Connecting…"));
                        return Ok(Pairing::Paired);
                    }
                    Err(e) => {
                        logln!("[daemon] pairing attempt: {e:#}");
                        retry = true;
                    }
                },
                _ = sleep_until(deadline) => {} // the next turn reports the expiry
                c = jobs.recv() => match c {
                    None => return Ok(Pairing::Shutdown),
                    Some(Cmd::PairBegin { reply }) => return Ok(Pairing::Restart(reply)),
                    Some(Cmd::PairCancel { reply }) => {
                        let _ = reply.send(json!({ "event": "ok" }));
                        return Ok(Pairing::Ended("Pairing cancelled.".into()));
                    }
                    Some(Cmd::GetCode { reply, .. }) => {
                        let _ = reply.send(error_reply("not_paired", "Finish pairing your phone first."));
                    }
                    Some(Cmd::Unpair { reply }) => {
                        let _ = reply.send(unpaired_reply(false));
                    }
                },
            }
        }
    }

    /// Answer a command while the phone is unreachable. `true` if it unpaired the phone.
    fn offline(&self, cmd: Cmd, why: &str) -> Result<bool> {
        match cmd {
            Cmd::GetCode { reply, .. } => {
                let _ = reply.send(error_reply("phone_unreachable", why));
            }
            Cmd::PairBegin { reply } => {
                let _ = reply.send(already_paired());
            }
            Cmd::PairCancel { reply } => {
                let _ = reply.send(json!({ "event": "ok" }));
            }
            Cmd::Unpair { reply } => {
                self.store.forget_phone()?;
                self.set(LinkState::NotPaired, "Removed. Also remove this computer in the phone app's list.");
                let _ = reply.send(unpaired_reply(false));
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Paired: keep the link up (PROTOCOL.md section 9). `false` on shutdown, `true` once unpaired.
    async fn paired(&self, phone_key: PublicKey, jobs: &mut mpsc::Receiver<Cmd>) -> Result<bool> {
        let mut backoff = Duration::from_secs(1);
        let mut pending: Option<Cmd> = None;
        let mut failures = Failures::default();
        loop {
            if self.state.borrow().state != LinkState::Connecting {
                self.set(LinkState::Connecting, "Connecting to your phone…");
            }
            let started = Instant::now();
            let attempt = reach(&self.adapter, &mut failures, Duration::from_secs(20), |phone| {
                connect(phone, self.keys.clone(), phone_key, self.mtu)
            })
            .await;
            match attempt {
                Ok(mut s) => {
                    let waiting = if pending.is_some() { "; a code request was waiting" } else { "" };
                    logln!("[daemon] connected in {} ms{waiting}", started.elapsed().as_millis());
                    self.set(LinkState::Connected, "Connected to your phone.");
                    backoff = Duration::from_secs(1);
                    let r = self.hold(&mut s, jobs, pending.take()).await;
                    let _ = s.peripheral.disconnect().await;
                    match r {
                        Ok(Hold::Shutdown) => return Ok(false),
                        Ok(Hold::Unpaired) => return Ok(true),
                        Err(e) if e.is::<PhoneUnpaired>() => {
                            self.store.forget_phone()?;
                            logln!("[daemon] the phone unpaired this computer; its key is forgotten");
                            self.set(LinkState::NotPaired, "Your phone removed this computer. Pair again to use it.");
                            return Ok(true);
                        }
                        Err(e) => logln!("[daemon] link lost: {e:#}"),
                    }
                }
                Err(e) => {
                    logln!("[daemon] connect failed: {e:#} (retry in {backoff:?})");
                    let why = format!("could not reach the phone: {e:#}");
                    for c in pending.take().into_iter().chain(std::iter::from_fn(|| jobs.try_recv().ok())) {
                        if self.offline(c, &why)? {
                            return Ok(true);
                        }
                    }
                }
            }
            self.set(LinkState::Disconnected, "Can't reach your phone. Open the phone app and turn on Bluetooth; retrying…");
            // A code request cuts the wait short: someone is waiting, so try now.
            tokio::select! {
                _ = sleep(backoff) => {}
                c = jobs.recv() => match c {
                    None => return Ok(false),
                    Some(c @ Cmd::GetCode { .. }) => pending = Some(c),
                    Some(c) => {
                        if self.offline(c, "")? {
                            return Ok(true);
                        }
                    }
                },
            }
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }

    /// Hold a connected session until it fails (`Err`), shuts down, or is unpaired.
    async fn hold(&self, s: &mut Session, jobs: &mut mpsc::Receiver<Cmd>, first: Option<Cmd>) -> Result<Hold> {
        if let Some(c) = first {
            if let Some(h) = self.on_cmd(s, c).await? {
                return Ok(h);
            }
        }
        let mut next_ping = Instant::now() + PING_EVERY;
        loop {
            tokio::select! {
                c = jobs.recv() => match c {
                    Some(c) => {
                        if let Some(h) = self.on_cmd(s, c).await? {
                            return Ok(h);
                        }
                        next_ping = Instant::now() + PING_EVERY;
                    }
                    None => return Ok(Hold::Shutdown),
                },
                _ = sleep_until(next_ping) => {
                    ping(s).await?;
                    next_ping = Instant::now() + PING_EVERY;
                }
                n = s.notifications.next() => {
                    let n = n.context("notification stream ended (link dropped?)")?;
                    if n.uuid == RSP {
                        let out = s.engine.on_packet(&n.value);
                        s.write_all(out.send).await?;
                        for ev in out.events {
                            idle_event(ev)?;
                        }
                    }
                }
            }
        }
    }

    /// One command on the live session. `Some` ends the session.
    async fn on_cmd(&self, s: &mut Session, cmd: Cmd) -> Result<Option<Hold>> {
        match cmd {
            Cmd::GetCode { origin, username, icon, reply } => serve_job(s, origin, username, icon, reply).await?,
            Cmd::PairBegin { reply } => {
                let _ = reply.send(already_paired());
            }
            Cmd::PairCancel { reply } => {
                let _ = reply.send(json!({ "event": "ok" }));
            }
            Cmd::Unpair { reply } => {
                // Tell the phone (it removes this computer too), then forget it here regardless.
                let told = async {
                    let p = s.engine.unpair()?;
                    s.write_all(p).await
                }
                .await
                .is_ok();
                self.store.forget_phone()?;
                logln!("[daemon] unpaired (phone told: {told})");
                self.set(
                    LinkState::NotPaired,
                    if told {
                        "Unpaired. Your phone has removed this computer too."
                    } else {
                        "Removed here. Also remove this computer in the phone app's list."
                    },
                );
                let _ = reply.send(unpaired_reply(told));
                return Ok(Some(Hold::Unpaired));
            }
        }
        Ok(None)
    }
}

async fn link_task(mtu: Option<usize>, state: watch::Sender<Status>, mut jobs: mpsc::Receiver<Cmd>) -> Result<()> {
    let store = Store::open()?;
    let keys = store.identity()?;
    let adapter = Manager::new().await?.adapters().await?.into_iter().next().context("no Bluetooth adapter found")?;
    Link { store, keys, adapter, mtu, state }.run(&mut jobs).await
}

/// Resolves on Ctrl-C. Never resolves if there is no console to deliver one (started hidden).
async fn ctrl_c() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

pub async fn run(mtu: Option<usize>) -> Result<()> {
    let store = Store::open()?;
    // Held for the daemon's lifetime; the OS releases it if the process dies. Two clicks at once
    // can start two daemons, and only one may own the Bluetooth link.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(store.path().join("daemon.lock"))
        .context("open daemon.lock")?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => bail!("a daemon is already running"),
        Err(std::fs::TryLockError::Error(e)) => return Err(e).context("lock daemon.lock"),
    }

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.context("bind 127.0.0.1")?;
    let port = listener.local_addr()?.port();
    let token = ipc::new_token()?;
    ipc::write_info(store.path(), &DaemonInfo { port, token: token.clone(), pid: std::process::id() })?;
    logln!("[daemon] pid {} listening on 127.0.0.1:{port} (Ctrl-C or `otp_from_phone_helper stop` to stop)", std::process::id());

    let (state_tx, state_rx) = watch::channel(Status::new(LinkState::Connecting, "Starting…"));
    let (job_tx, job_rx) = mpsc::channel(4);
    let server = Server::new(&token, state_rx, job_tx);
    let stop = server.stop.clone();
    let result = tokio::select! {
        r = link_task(mtu, state_tx, job_rx) => r,
        _ = server.serve(listener) => Ok(()),
        _ = stop.notified() => {
            logln!("[daemon] stop requested");
            Ok(())
        }
        _ = ctrl_c() => {
            logln!("[daemon] stopping");
            Ok(())
        }
    };
    ipc::remove_info(store.path(), &token);
    drop(lock);
    result
}

/// Stop a running daemon so the CLI can use Bluetooth. `true` if one was running.
pub fn stop_running() -> Result<bool> {
    let store = Store::open()?;
    let Some(info) = crate::nmhost::running(&store) else {
        return Ok(false);
    };
    crate::nmhost::ask_daemon(&info, &json!({ "cmd": "shutdown", "token": info.token }))?;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        if crate::nmhost::running(&store).is_none() {
            std::thread::sleep(Duration::from_millis(500)); // let the OS release the BLE link
            return Ok(true);
        }
    }
    bail!("the daemon did not stop (pid {})", info.pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nmhost::ask_daemon;

    /// A real server on a real socket, with a fake link task in place of the phone.
    async fn start() -> (DaemonInfo, mpsc::Receiver<Cmd>, watch::Sender<Status>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = ipc::new_token().unwrap();
        let (state_tx, state_rx) = watch::channel(Status::new(LinkState::Connected, "Connected to your phone."));
        let (job_tx, job_rx) = mpsc::channel(4);
        tokio::spawn(Server::new(&token, state_rx, job_tx).serve(listener));
        (DaemonInfo { port, token, pid: 0 }, job_rx, state_tx)
    }

    async fn ask(info: &DaemonInfo, mut req: Value) -> Value {
        if req.get("token").is_none() {
            req["token"] = info.token.clone().into();
        }
        let info = DaemonInfo { port: info.port, token: info.token.clone(), pid: 0 };
        tokio::task::spawn_blocking(move || ask_daemon(&info, &req)).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn status_needs_the_token() {
        let (info, _jobs, state) = start().await;
        let bad = ask(&info, json!({ "cmd": "status", "token": "0".repeat(64) })).await;
        assert_eq!(bad["code"], "unauthorized");
        let missing = ask(&info, json!({ "cmd": "status", "token": null })).await;
        assert_eq!(missing["code"], "malformed");
        assert_eq!(
            ask(&info, json!({ "cmd": "status" })).await,
            json!({ "event": "link", "state": "connected", "message": "Connected to your phone.", "version": env!("CARGO_PKG_VERSION") })
        );
        state.send_replace(Status::new(LinkState::Disconnected, "x"));
        assert_eq!(ask(&info, json!({ "cmd": "status" })).await["state"], "disconnected");
        assert_eq!(ask(&info, json!({ "cmd": "enroll" })).await["code"], "unsupported");
    }

    #[tokio::test]
    async fn pairing_commands_reach_the_link_task_only_when_unpaired() {
        let (info, mut jobs, state) = start().await;
        // Paired (connected): refused by the server without bothering the link task.
        assert_eq!(ask(&info, json!({ "cmd": "pair_begin" })).await["code"], "already_paired");
        assert!(jobs.try_recv().is_err());

        state.send_replace(Status::new(LinkState::NotPaired, "Not paired with a phone yet."));
        tokio::spawn(async move {
            while let Some(c) = jobs.recv().await {
                match c {
                    Cmd::PairBegin { reply } => drop(reply.send(json!({ "event": "pair_offer", "uri": "otp-from-phone://pair?x" }))),
                    Cmd::PairCancel { reply } => drop(reply.send(json!({ "event": "ok" }))),
                    Cmd::Unpair { reply } => drop(reply.send(unpaired_reply(false))),
                    Cmd::GetCode { reply, .. } => drop(reply.send(error_reply("not_paired", "x"))),
                }
            }
        });
        assert_eq!(ask(&info, json!({ "cmd": "pair_begin" })).await["event"], "pair_offer");
        assert_eq!(ask(&info, json!({ "cmd": "pair_cancel" })).await["event"], "ok");
        assert_eq!(ask(&info, json!({ "cmd": "unpair" })).await, json!({ "event": "unpaired", "told_phone": false }));
        assert_eq!(ask(&info, json!({ "cmd": "get_code", "origin": "https://a.example" })).await["code"], "not_paired");
    }

    #[test]
    fn icons_must_be_small_pngs() {
        use base64::Engine as _;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let png = [b"\x89PNG\r\n\x1a\n".as_slice(), &[0u8; 100]].concat();
        assert_eq!(decode_icon(Some(&b64(&png))), Some(png));
        assert_eq!(decode_icon(Some(&b64(b"GIF89a..."))), None);
        assert_eq!(decode_icon(Some(&b64(&[b"\x89PNG".as_slice(), &[0u8; 4000]].concat()))), None);
        assert_eq!(decode_icon(Some("not base64!")), None);
        assert_eq!(decode_icon(None), None);
    }

    #[test]
    fn pairing_qr_is_an_svg_image() {
        let svg = crate::qr_svg("otp-from-phone://pair?v=1&id=AAAA&psk=BBBB&name=Laptop").unwrap();
        assert!(svg.starts_with("<?xml") && svg.contains("<svg"));
    }

    #[tokio::test]
    async fn shutdown_needs_the_token_and_signals_stop() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = ipc::new_token().unwrap();
        let (_state_tx, state_rx) = watch::channel(Status::new(LinkState::Connected, ""));
        let (job_tx, _job_rx) = mpsc::channel(4);
        let server = Server::new(&token, state_rx, job_tx);
        let stop = server.stop.clone();
        tokio::spawn(server.serve(listener));
        let info = DaemonInfo { port, token, pid: 0 };
        let bad = ask(&info, json!({ "cmd": "shutdown", "token": "1".repeat(64) })).await;
        assert_eq!(bad["code"], "unauthorized");
        assert!(timeout(Duration::from_millis(50), stop.notified()).await.is_err());
        assert_eq!(ask(&info, json!({ "cmd": "shutdown" })).await["event"], "stopping");
        timeout(Duration::from_secs(1), stop.notified()).await.unwrap();
    }

    #[tokio::test]
    async fn get_code_reaches_the_link_task_and_back() {
        let (info, mut jobs, _state) = start().await;
        tokio::spawn(async move {
            while let Some(Cmd::GetCode { origin, username, reply, .. }) = jobs.recv().await {
                assert_eq!(username.as_deref(), Some("alice"));
                let _ = reply.send(json!({ "event": "code", "code": "123456", "origin": origin }));
            }
        });
        let r = ask(&info, json!({ "cmd": "get_code", "origin": "https://example.com", "username": "alice" })).await;
        assert_eq!(r, json!({ "event": "code", "code": "123456", "origin": "https://example.com" }));
        let http = ask(&info, json!({ "cmd": "get_code", "origin": "http://example.com" })).await;
        assert_eq!(http["code"], "malformed");
    }

    #[tokio::test]
    async fn second_request_while_one_is_pending_is_busy() {
        let (info, mut jobs, _state) = start().await;
        let i2 = DaemonInfo { port: info.port, token: info.token.clone(), pid: 0 };
        let first = tokio::spawn(async move { ask(&i2, json!({ "cmd": "get_code", "origin": "https://a.example" })).await });
        let Some(Cmd::GetCode { reply: held, .. }) = jobs.recv().await else { panic!("expected get_code") };
        // The first request is now "awaiting approval".
        let second = ask(&info, json!({ "cmd": "get_code", "origin": "https://b.example" })).await;
        assert_eq!(second["code"], "busy");
        held.send(json!({ "event": "code", "code": "1" })).unwrap();
        assert_eq!(first.await.unwrap()["code"], "1");
    }

    /// Chrome closes the shim when the tab goes away; its connection here closes with it.
    #[tokio::test]
    async fn a_client_that_hangs_up_takes_its_request_back() {
        let (info, mut jobs, _state) = start().await;
        let mut client = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        let line = json!({ "cmd": "get_code", "origin": "https://a.example", "token": info.token }).to_string() + "\n";
        client.write_all(line.as_bytes()).await.unwrap();
        let Some(Cmd::GetCode { reply: mut held, .. }) = jobs.recv().await else { panic!("expected get_code") };
        assert!(timeout(Duration::from_millis(100), held.closed()).await.is_err(), "still wanted");

        drop(client);
        timeout(Duration::from_secs(5), held.closed()).await.expect("the link task is told");
        // And the next request isn't `busy` because of it.
        let next = tokio::spawn(async move { ask(&info, json!({ "cmd": "get_code", "origin": "https://b.example" })).await });
        let Some(Cmd::GetCode { origin, reply, .. }) = jobs.recv().await else { panic!("expected get_code") };
        assert_eq!(origin, "https://b.example");
        reply.send(json!({ "event": "code", "code": "1" })).unwrap();
        assert_eq!(next.await.unwrap()["code"], "1");
    }

    #[tokio::test]
    async fn oversized_or_unterminated_requests_get_no_answer() {
        use std::io::{Read, Write};
        let (info, _jobs, _state) = start().await;
        let port = info.port;
        tokio::task::spawn_blocking(move || {
            let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let _ = c.write_all(&vec![b'x'; MAX_LINE as usize + 10]); // may hit a reset once dropped
            let mut buf = Vec::new();
            let _ = c.read_to_end(&mut buf);
            assert!(buf.is_empty());
        })
        .await
        .unwrap();
    }
}
