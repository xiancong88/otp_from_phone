//! The program Chrome starts for each request, with a stand-in for the daemon.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The next request that isn't the shim's check that a daemon is running, which is answered here.
fn next_request(daemon: &TcpListener) -> (TcpStream, Value) {
    loop {
        let (mut conn, _) = daemon.accept().unwrap();
        let mut line = String::new();
        BufReader::new(conn.try_clone().unwrap()).read_line(&mut line).unwrap();
        let req: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(req["token"], TOKEN);
        if req["cmd"] != "status" {
            return (conn, req);
        }
        writeln!(conn, "{}", json!({ "event": "link", "state": "connected" })).unwrap();
    }
}

/// The shim's config folder, removed at the end of the test.
struct Config(std::path::PathBuf);

impl Drop for Config {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn start_shim(name: &str) -> (Child, TcpListener, Config) {
    let config = std::env::temp_dir().join(format!("otp_from_phone_shim_test-{name}-{}", std::process::id()));
    std::fs::create_dir_all(config.join("otp_from_phone")).unwrap();
    let daemon = TcpListener::bind("127.0.0.1:0").unwrap();
    let info = json!({ "port": daemon.local_addr().unwrap().port(), "token": TOKEN, "pid": 0 });
    std::fs::write(config.join("otp_from_phone/daemon.json"), info.to_string()).unwrap();
    let shim = Command::new(env!("CARGO_BIN_EXE_otp_from_phone_helper"))
        .arg("chrome-extension://ihemlijhghgnifafjhodmflecfoaaplc/")
        .env("APPDATA", &config)
        .env("XDG_CONFIG_HOME", &config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    (shim, daemon, Config(config))
}

fn send(shim: &mut Child, msg: Value) {
    let body = msg.to_string();
    let stdin = shim.stdin.as_mut().unwrap();
    stdin.write_all(&(body.len() as u32).to_ne_bytes()).unwrap();
    stdin.write_all(body.as_bytes()).unwrap();
}

fn wait_for_exit(shim: &mut Child) {
    let start = Instant::now();
    while shim.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(5) {
            shim.kill().unwrap();
            panic!("the shim is still running");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn relays_a_request_and_its_answer() {
    let (mut shim, daemon, _config) = start_shim("relay");
    send(&mut shim, json!({ "cmd": "get_code", "origin": "https://a.example" }));
    let (mut conn, req) = next_request(&daemon);
    assert_eq!(req["origin"], "https://a.example");
    writeln!(conn, "{}", json!({ "event": "code", "code": "123456" })).unwrap();

    let out = shim.stdout.as_mut().unwrap();
    let mut len = [0; 4];
    out.read_exact(&mut len).unwrap();
    let mut body = vec![0; u32::from_ne_bytes(len) as usize];
    out.read_exact(&mut body).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["code"], "123456");
    drop(shim.stdin.take());
    wait_for_exit(&mut shim);
}

#[test]
fn hangs_up_on_the_daemon_when_chrome_closes_the_port() {
    let (mut shim, daemon, _config) = start_shim("close");
    send(&mut shim, json!({ "cmd": "get_code", "origin": "https://a.example" }));
    let (mut conn, _) = next_request(&daemon);
    conn.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    assert!(conn.read(&mut [0; 1]).is_err(), "still waiting for the answer");

    drop(shim.stdin.take()); // as Chrome does when the extension disconnects
    conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    match conn.read(&mut [0; 1]) {
        Ok(0) => {}
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {} // Windows
        other => panic!("not hung up: {other:?}"),
    }
    wait_for_exit(&mut shim);
}
