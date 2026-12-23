//! Chrome native messaging (PROTOCOL.md section 8): the shim Chrome launches, and `install-host`.
//!
//! The shim holds no keys and no Bluetooth: it relays each message to the daemon (ipc.rs) and the
//! answer back. Chrome starts a fresh shim per `connectNative`, so it must start fast and stay thin.
//! If no daemon is running (first click after login) the shim starts one, hidden, and waits for it.
//! stdout is the message channel: diagnostics go to stderr only.

use crate::ipc::{self, error_reply, DaemonInfo};
use crate::store::Store;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const HOST_NAME: &str = "com.otpfromphone.helper";
/// Fixed by the `key` in extension/manifest.json, so it is the same wherever the folder is loaded from.
pub const EXTENSION_ID: &str = "ihemlijhghgnifafjhodmflecfoaaplc";
/// The Chrome Web Store copy's id, assigned when it is first uploaded (the store doesn't accept the
/// manifest's `key`). Empty until then. The helper accepts both, so either copy works.
pub const STORE_EXTENSION_ID: &str = "";

/// The extensions allowed to start the helper.
fn default_ids() -> Vec<&'static str> {
    [EXTENSION_ID, STORE_EXTENSION_ID].into_iter().filter(|id| !id.is_empty()).collect()
}
/// The extension, built into the helper so `setup` can install both from one file.
const EXTENSION_FILES: [(&str, &[u8]); 19] = [
    ("manifest.json", include_bytes!("../../extension/manifest.json")),
    ("background.js", include_bytes!("../../extension/background.js")),
    ("automatic.js", include_bytes!("../../extension/automatic.js")),
    ("auto.js", include_bytes!("../../extension/auto.js")),
    ("boxes.js", include_bytes!("../../extension/boxes.js")),
    ("fill.js", include_bytes!("../../extension/fill.js")),
    ("native.js", include_bytes!("../../extension/native.js")),
    ("setup.html", include_bytes!("../../extension/setup.html")),
    ("setup.js", include_bytes!("../../extension/setup.js")),
    ("remember.js", include_bytes!("../../extension/remember.js")),
    ("remember.html", include_bytes!("../../extension/remember.html")),
    ("remember-page.js", include_bytes!("../../extension/remember-page.js")),
    ("watch.js", include_bytes!("../../extension/watch.js")),
    ("icon.js", include_bytes!("../../extension/icon.js")),
    ("play-qr.svg", include_bytes!("../../extension/play-qr.svg")),
    ("icons/16.png", include_bytes!("../../extension/icons/16.png")),
    ("icons/32.png", include_bytes!("../../extension/icons/32.png")),
    ("icons/48.png", include_bytes!("../../extension/icons/48.png")),
    ("icons/128.png", include_bytes!("../../extension/icons/128.png")),
];
/// Chrome caps host-to-extension messages at 1 MB; apply the same cap inbound.
const MAX_MSG: u32 = 1024 * 1024;
/// Longer than the daemon's own job deadline, so the daemon is the one that reports a timeout.
const REPLY_WAIT: Duration = Duration::from_secs(110);
/// How long a freshly started daemon gets to start listening.
const START_WAIT: Duration = Duration::from_secs(5);

pub fn run_shim() -> Result<()> {
    // Read on a thread of its own, to notice while waiting for an answer that Chrome closed the port
    // (the tab is gone). Exiting then closes the connection to the daemon, which takes the request back.
    let (messages, inbox) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let end = loop {
            match read_msg(&mut stdin) {
                Ok(Some(msg)) => drop(messages.send(msg)),
                Ok(None) => break 0,
                Err(e) => {
                    eprintln!("otp_from_phone shim: {e:#}");
                    break 1;
                }
            }
        };
        std::process::exit(end);
    });
    let mut stdout = std::io::stdout().lock();
    for msg in inbox {
        write_msg(&mut stdout, &relay(msg))?;
    }
    Ok(())
}

/// One Chrome message: 4-byte length in native byte order, then UTF-8 JSON. `None` at end of input.
fn read_msg(r: &mut impl Read) -> Result<Option<Value>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let n = u32::from_ne_bytes(len);
    if n > MAX_MSG {
        bail!("message from the browser too large ({n} bytes)");
    }
    let mut buf = vec![0; n as usize];
    r.read_exact(&mut buf)?;
    Ok(Some(serde_json::from_slice(&buf).context("message from the browser is not JSON")?))
}

fn write_msg(w: &mut impl Write, v: &Value) -> Result<()> {
    let b = serde_json::to_vec(v)?;
    w.write_all(&(b.len() as u32).to_ne_bytes())?;
    w.write_all(&b)?;
    w.flush()?;
    Ok(())
}

fn relay(msg: Value) -> Value {
    let Value::Object(mut m) = msg else {
        return error_reply("malformed", "expected a JSON object");
    };
    let info = match ensure_daemon() {
        Ok(i) => i,
        Err(reply) => return reply,
    };
    m.insert("token".into(), info.token.clone().into());
    match ask_daemon(&info, &Value::Object(m)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("otp_from_phone shim: {e:#}");
            let code = if e.is::<NotListening>() { "daemon_not_running" } else { "helper_error" };
            error_reply(code, format!("{e:#}"))
        }
    }
}

/// The daemon's address and token if one is running and answers with our token.
pub fn running(store: &Store) -> Option<DaemonInfo> {
    let info = ipc::read_info(store.path()).ok()?;
    let probe = json!({ "cmd": "status", "token": info.token });
    let r = ask_daemon(&info, &probe).ok()?;
    (r["event"] == "link").then_some(info)
}

/// The running daemon, starting one first if there is none.
fn ensure_daemon() -> Result<DaemonInfo, Value> {
    let fail = |code: &str, msg: String| {
        eprintln!("otp_from_phone shim: {msg}");
        error_reply(code, msg)
    };
    let store = Store::open().map_err(|e| fail("helper_error", format!("{e:#}")))?;
    if let Some(info) = running(&store) {
        return Ok(info);
    }
    spawn_daemon(&store).map_err(|e| fail("daemon_not_running", format!("could not start the daemon: {e:#}")))?;
    let deadline = Instant::now() + START_WAIT;
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(info) = running(&store) {
            return Ok(info);
        }
    }
    let log = store.path().join("daemon.log");
    Err(fail("daemon_not_running", format!("the daemon did not start; see {}", log.display())))
}

/// `start`: make sure the daemon is running (it connects to the phone right away).
pub fn start() -> Result<()> {
    match ensure_daemon() {
        Ok(info) => {
            println!("Daemon running (pid {}).", info.pid);
            Ok(())
        }
        Err(e) => bail!("{}", e["message"].as_str().unwrap_or("could not start the daemon")),
    }
}

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "OTP from phone";
const STARTER: &str = if cfg!(windows) { "otp_from_phone_start.exe" } else { "otp_from_phone_start" };

/// `autostart on|off`: start the daemon at Windows sign-in (via `otp_from_phone_start` next to this helper).
pub fn autostart(on: bool) -> Result<()> {
    if !cfg!(windows) {
        bail!("starting at sign-in is set up on Windows only");
    }
    let args: Vec<String> = if on {
        let starter = std::env::current_exe()?.with_file_name(STARTER);
        if !starter.exists() {
            bail!("{} is missing next to the helper (build it with cargo build -p otp_from_phone_helper)", starter.display());
        }
        let cmd = format!("\"{}\"", starter.to_str().context("the helper's path is not valid UTF-8")?);
        ["add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &cmd, "/f"].map(String::from).to_vec()
    } else {
        ["delete", RUN_KEY, "/v", RUN_VALUE, "/f"].map(String::from).to_vec()
    };
    let ok = Command::new("reg").args(&args).stdout(Stdio::null()).stderr(Stdio::null()).status().context("run reg.exe")?.success();
    match (on, ok) {
        (true, false) => bail!("reg add {RUN_KEY} failed"),
        (true, true) => println!("Starts at sign-in: yes (turn off with: otp_from_phone_helper autostart off)"),
        (false, _) => println!("Starts at sign-in: no (the first click starts it instead)"),
    }
    Ok(())
}

/// Start `otp_from_phone_helper daemon` detached from Chrome, with no window, logging to daemon.log.
fn spawn_daemon(store: &Store) -> Result<()> {
    let log = std::fs::OpenOptions::new().create(true).append(true).open(store.path().join("daemon.log"))?;
    let mut cmd = Command::new(std::env::current_exe()?);
    // Never inherit the shim's stdout: that is Chrome's message pipe.
    cmd.arg("daemon").stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Outlive Chrome's job object when it allows that; otherwise start inside it.
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        if cmd.spawn().is_ok() {
            return Ok(());
        }
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().context("spawn")?;
    Ok(())
}

/// Nothing accepted the connection: the daemon is gone and `daemon.json` is stale.
#[derive(Debug)]
struct NotListening;

impl std::fmt::Display for NotListening {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the daemon is not listening")
    }
}

impl std::error::Error for NotListening {}

/// Send one request line to the daemon and read its one-line answer.
pub fn ask_daemon(info: &DaemonInfo, req: &Value) -> Result<Value> {
    let addr = SocketAddr::from(([127, 0, 0, 1], info.port));
    let mut conn = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|_| NotListening)?;
    conn.set_read_timeout(Some(REPLY_WAIT))?;
    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    conn.write_all(line.as_bytes()).context("send to daemon")?;
    let mut resp = String::new();
    BufReader::new(conn.take(MAX_MSG as u64)).read_line(&mut resp).context("read from daemon")?;
    serde_json::from_str(&resp).context("bad reply from daemon")
}

fn valid_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// Where `browser` looks for a host manifest, and (Windows) the registry key that points at it.
fn manifest_location(browser: &str) -> Result<(PathBuf, Option<String>)> {
    let file = format!("{HOST_NAME}.json");
    #[cfg(windows)]
    {
        let key = match browser {
            "chrome" => r"Software\Google\Chrome",
            "edge" => r"Software\Microsoft\Edge",
            "chromium" => r"Software\Chromium",
            _ => bail!("unknown browser {browser:?} (chrome, edge or chromium)"),
        };
        let dir = Store::open()?.path().join(browser);
        Ok((dir.join(file), Some(format!(r"HKCU\{key}\NativeMessagingHosts\{HOST_NAME}"))))
    }
    #[cfg(not(windows))]
    {
        let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
        #[cfg(target_os = "macos")]
        let base = home.join("Library/Application Support").join(match browser {
            "chrome" => "Google/Chrome",
            "edge" => "Microsoft Edge",
            "chromium" => "Chromium",
            _ => bail!("unknown browser {browser:?} (chrome, edge or chromium)"),
        });
        #[cfg(not(target_os = "macos"))]
        let base = home.join(".config").join(match browser {
            "chrome" => "google-chrome",
            "edge" => "microsoft-edge",
            "chromium" => "chromium",
            _ => bail!("unknown browser {browser:?} (chrome, edge or chromium)"),
        });
        Ok((base.join("NativeMessagingHosts").join(file), None))
    }
}

fn host_manifest(exe: &str, extension_ids: &[&str]) -> Value {
    json!({
        "name": HOST_NAME,
        "description": "OTP over BLE helper",
        "path": exe,
        "type": "stdio",
        "allowed_origins": extension_ids.iter().map(|id| format!("chrome-extension://{id}/")).collect::<Vec<_>>(),
    })
}

/// Register `exe` as the native-messaging host for `browser`, callable only by `extension_ids`.
fn register(exe: &std::path::Path, extension_ids: &[&str], browser: &str) -> Result<()> {
    let exe = exe.to_str().context("the helper's path is not valid UTF-8")?;
    let (path, reg_key) = manifest_location(browser)?;
    std::fs::create_dir_all(path.parent().context("manifest path has no parent")?)?;
    std::fs::write(&path, serde_json::to_string_pretty(&host_manifest(exe, extension_ids))?)
        .with_context(|| format!("write {}", path.display()))?;
    if let Some(key) = reg_key {
        let path_str = path.to_str().context("manifest path is not valid UTF-8")?;
        let ok = Command::new("reg")
            .args(["add", &key, "/ve", "/t", "REG_SZ", "/d", path_str, "/f"])
            .stdout(Stdio::null())
            .status()
            .context("run reg.exe")?
            .success();
        if !ok {
            bail!("reg add {key} failed");
        }
    }
    println!("  registered for {browser}: {}", path.display());
    Ok(())
}

/// `install-host`: register this executable where it is, for a given (or the built-in) extension id.
pub fn install(extension_id: Option<&str>, browser: &str) -> Result<()> {
    let ids = match extension_id {
        Some(id) if !valid_extension_id(id) => {
            bail!("{id:?} is not an extension id (32 letters a-p, shown on chrome://extensions)")
        }
        Some(id) => vec![id],
        None => default_ids(),
    };
    let exe = std::env::current_exe().context("locate this executable")?;
    register(&exe, &ids, browser)?;
    println!("{browser} will start: {}  (re-run if you move it)", exe.display());
    Ok(())
}

/// `uninstall-host`: undo `install-host` for `browser` (the installer's uninstaller runs this).
pub fn uninstall(browser: &str) -> Result<()> {
    let (path, reg_key) = manifest_location(browser)?;
    let _ = std::fs::remove_file(&path);
    if let Some(key) = reg_key {
        let _ = Command::new("reg").args(["delete", &key, "/f"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    println!("  unregistered for {browser}");
    Ok(())
}

/// The native-messaging host name before the project was renamed.
const LEGACY_HOST_NAME: &str = "com.otpble.helper";

/// Remove what copies under earlier names left behind: stop their daemon (it would hold the
/// Bluetooth link), unregister the old host name, and delete their folders. The keys were already
/// copied by `Store::open`. Best effort: anything left over is harmless.
fn retire_legacy() {
    let _ = Store::open(); // copies the keys over first, if that hasn't happened yet
    let olds = Store::legacy_dirs();
    if olds.is_empty() {
        return;
    }
    for old in &olds {
        if let Ok(info) = ipc::read_info(old) {
            if ask_daemon(&info, &json!({ "cmd": "shutdown", "token": info.token })).is_ok() {
                println!("Stopped the old daemon from {}.", old.display());
                std::thread::sleep(Duration::from_millis(1500));
            }
        }
    }
    for browser in ["chrome", "edge", "chromium"] {
        if let Ok((path, reg_key)) = manifest_location(browser) {
            let _ = std::fs::remove_file(path.with_file_name(format!("{LEGACY_HOST_NAME}.json")));
            if let Some(key) = reg_key {
                let key = key.replace(HOST_NAME, LEGACY_HOST_NAME);
                let _ = Command::new("reg").args(["delete", &key, "/f"]).stdout(Stdio::null()).stderr(Stdio::null()).status();
            }
        }
    }
    if let Ok(dir) = install_dir() {
        for name in crate::store::LEGACY_DIRS {
            let _ = std::fs::remove_dir_all(dir.with_file_name(name));
        }
    }
    for old in &olds {
        let _ = std::fs::remove_dir_all(old);
    }
    println!("Removed the install from before the rename to OTP from phone.");
}

/// Where `setup` installs the helper and the extension.
fn install_dir() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_DATA_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .context("cannot locate a data directory (LOCALAPPDATA / XDG_DATA_HOME / HOME)")?;
    Ok(base.join("otp_from_phone"))
}

/// Browsers to register with: Chrome and Edge on Windows (registry keys are harmless if a browser
/// is absent), elsewhere whichever have a profile directory, falling back to Chrome.
fn browsers_present() -> Vec<&'static str> {
    if cfg!(windows) {
        return vec!["chrome", "edge"];
    }
    let found: Vec<_> = ["chrome", "edge", "chromium"]
        .into_iter()
        .filter(|b| {
            manifest_location(b).is_ok_and(|(p, _)| p.parent().and_then(|d| d.parent()).is_some_and(|d| d.exists()))
        })
        .collect();
    if found.is_empty() { vec!["chrome"] } else { found }
}

/// `setup`: copy the helper and the extension to a fixed folder and register the host. Safe to re-run
/// after rebuilding (then press reload on the extension card).
pub fn setup() -> Result<()> {
    retire_legacy();
    let dir = install_dir()?;
    let ext_dir = dir.join("extension");
    std::fs::create_dir_all(&ext_dir).with_context(|| format!("create {}", ext_dir.display()))?;

    let exe_name = if cfg!(windows) { "otp_from_phone_helper.exe" } else { "otp_from_phone_helper" };
    let target = dir.join(exe_name);
    let me = std::env::current_exe().context("locate this executable")?;
    let same = std::fs::canonicalize(&me).ok() == std::fs::canonicalize(&target).ok();
    if !same {
        // A running daemon holds the old copy open (Windows refuses to overwrite it).
        if crate::daemon::stop_running()? {
            println!("Stopped the running daemon (the next click restarts it).");
        }
        std::fs::copy(&me, &target).with_context(|| format!("copy the helper to {}", target.display()))?;
        let starter = me.with_file_name(STARTER);
        if starter.exists() {
            std::fs::copy(&starter, dir.join(STARTER)).with_context(|| format!("copy {STARTER}"))?;
        }
    }
    println!("Helper:    {}", target.display());

    for (name, body) in EXTENSION_FILES {
        let path = ext_dir.join(name);
        std::fs::create_dir_all(path.parent().context("extension file has no parent")?)?;
        std::fs::write(&path, body).with_context(|| format!("write extension/{name}"))?;
    }
    println!("Extension: {}", ext_dir.display());

    println!("Native-messaging host:");
    for b in browsers_present() {
        register(&target, &default_ids(), b)?;
    }

    // Connect now and at every sign-in, so the first click doesn't wait for Bluetooth.
    if cfg!(windows) && dir.join(STARTER).exists() {
        let set = Command::new(dir.join(exe_name)).args(["autostart", "on"]).status();
        if !set.is_ok_and(|s| s.success()) {
            println!("(Couldn't set it to start at sign-in; the first click starts it instead.)");
        }
    }
    let _ = Command::new(dir.join(exe_name)).arg("start").stdout(Stdio::null()).status();

    println!("\nLast step, once: open chrome://extensions, turn on Developer mode, click \"Load unpacked\"");
    println!("and choose:\n\n    {}\n", ext_dir.display());
    println!("(Already loaded? Just press its reload button.) The background daemon is running and");
    println!("connects to your phone on its own, now and whenever you sign in to Windows.");
    #[cfg(windows)]
    {
        let _ = Command::new("explorer").arg(&ext_dir).spawn();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_framing_roundtrip_and_eof() {
        let mut buf = Vec::new();
        write_msg(&mut buf, &json!({ "cmd": "status" })).unwrap();
        write_msg(&mut buf, &json!({ "cmd": "get_code", "origin": "https://example.com" })).unwrap();
        assert_eq!(&buf[..4], &(16u32).to_ne_bytes());
        let mut r = &buf[..];
        assert_eq!(read_msg(&mut r).unwrap().unwrap(), json!({ "cmd": "status" }));
        assert_eq!(read_msg(&mut r).unwrap().unwrap()["origin"], "https://example.com");
        assert!(read_msg(&mut r).unwrap().is_none());
    }

    #[test]
    fn oversized_message_is_refused_before_allocating() {
        let mut r = &(MAX_MSG + 1).to_ne_bytes()[..];
        assert!(read_msg(&mut r).is_err());
    }

    #[test]
    fn not_listening_is_reported_as_such() {
        // Grab a free port, then close it so nothing listens there.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let info = DaemonInfo { port, token: "0".repeat(64), pid: 0 };
        assert!(ask_daemon(&info, &json!({})).unwrap_err().is::<NotListening>());
    }

    #[test]
    fn built_in_id_matches_the_manifest_key() {
        use base64::Engine as _;
        use sha2::Digest as _;
        let manifest: Value = serde_json::from_slice(EXTENSION_FILES[0].1).unwrap();
        let der = base64::engine::general_purpose::STANDARD.decode(manifest["key"].as_str().unwrap()).unwrap();
        // Chrome's id: first 128 bits of SHA-256 of the public key, hex digits 0-f mapped to a-p.
        let id: String = sha2::Sha256::digest(&der)[..16]
            .iter()
            .flat_map(|b| [b >> 4, b & 15])
            .map(|n| (b'a' + n) as char)
            .collect();
        assert_eq!(id, EXTENSION_ID);
    }

    /// A file missing from the list would be missing from everyone's installed extension.
    #[test]
    fn every_extension_file_is_built_in() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../extension");
        let (mut on_disk, mut dirs) = (Vec::new(), vec![root.clone()]);
        while let Some(dir) = dirs.pop() {
            for path in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    on_disk.push(path.strip_prefix(&root).unwrap().to_str().unwrap().replace('\\', "/"));
                }
            }
        }
        on_disk.sort();
        let mut built_in = EXTENSION_FILES.map(|(name, _)| name.to_string());
        built_in.sort();
        assert_eq!(on_disk, built_in);
    }

    #[test]
    fn manifest_shape_and_id_check() {
        assert!(valid_extension_id("abcdefghijklmnopabcdefghijklmnop"));
        assert!(!valid_extension_id("abcdefghijklmnopabcdefghijklmnoq"));
        assert!(!valid_extension_id("abc"));
        let m = host_manifest("/opt/otp_from_phone_helper", &["abcdefghijklmnopabcdefghijklmnop", "ponmlkjihgfedcbaponmlkjihgfedcba"]);
        assert_eq!(m["name"], HOST_NAME);
        assert_eq!(m["allowed_origins"][0], "chrome-extension://abcdefghijklmnopabcdefghijklmnop/");
        assert_eq!(m["allowed_origins"][1], "chrome-extension://ponmlkjihgfedcbaponmlkjihgfedcba/");
        assert!(default_ids().iter().all(|id| valid_extension_id(id)));
    }
}
