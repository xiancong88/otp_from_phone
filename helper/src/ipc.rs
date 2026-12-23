//! Local link between the daemon and the Chrome-launched shim.
//!
//! The daemon listens on `127.0.0.1:<random port>` and writes the port and a fresh 32-byte token to
//! `daemon.json` in the store directory. Every request must carry that token, so the trust boundary
//! is "can read your profile folder", i.e. your user account (the same as `identity.key`).
//!
//! Wire format: one connection per request, one JSON object per line each way.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Longest request line the daemon accepts.
pub const MAX_LINE: u64 = 64 * 1024;

#[derive(Serialize, Deserialize)]
pub struct DaemonInfo {
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

fn info_path(dir: &Path) -> PathBuf {
    dir.join("daemon.json")
}

/// The `{ "event": "error" }` reply the extension understands (PROTOCOL.md section 8).
pub fn error_reply(code: &str, message: impl Into<String>) -> serde_json::Value {
    serde_json::json!({ "event": "error", "code": code, "message": message.into() })
}

pub fn new_token() -> Result<String> {
    let mut t = [0u8; 32];
    getrandom::getrandom(&mut t).map_err(|e| anyhow::anyhow!("randomness unavailable: {e}"))?;
    Ok(t.iter().map(|b| format!("{b:02x}")).collect())
}

/// Compare without an early exit, so response timing says nothing about how much of a guess matched.
pub fn token_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Write `daemon.json` owner-only (Unix) and atomically, so the shim never reads half a file.
pub fn write_info(dir: &Path, info: &DaemonInfo) -> Result<()> {
    let tmp = dir.join("daemon.json.tmp");
    let _ = fs::remove_file(&tmp);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(serde_json::to_string(info)?.as_bytes())?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, info_path(dir)).context("install daemon.json")
}

pub fn read_info(dir: &Path) -> Result<DaemonInfo> {
    let p = info_path(dir);
    let s = fs::read_to_string(&p).with_context(|| format!("read {}", p.display()))?;
    let info: DaemonInfo = serde_json::from_str(&s).context("daemon.json is corrupt")?;
    if info.token.len() != 64 {
        bail!("daemon.json has a malformed token");
    }
    Ok(info)
}

/// Remove `daemon.json`, but only if it still belongs to this process (a newer daemon may own it).
pub fn remove_info(dir: &Path, token: &str) {
    if read_info(dir).is_ok_and(|i| token_eq(&i.token, token)) {
        let _ = fs::remove_file(info_path(dir));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_shape_and_compare() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(token_eq(&a, &a.clone()));
        assert!(!token_eq(&a, &b));
        assert!(!token_eq(&a, &a[..63]));
    }

    #[test]
    fn info_roundtrip_and_owned_removal() {
        let dir = std::env::temp_dir().join(format!("otp_from_phone_ipc_test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let token = new_token().unwrap();
        write_info(&dir, &DaemonInfo { port: 4242, token: token.clone(), pid: 1 }).unwrap();
        let back = read_info(&dir).unwrap();
        assert_eq!((back.port, back.token.as_str()), (4242, token.as_str()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join("daemon.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        remove_info(&dir, &new_token().unwrap()); // someone else's token: file stays
        assert!(read_info(&dir).is_ok());
        remove_info(&dir, &token);
        assert!(read_info(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
