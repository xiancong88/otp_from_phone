//! Where the helper keeps its long-term identity and the paired phone's public key.
//!
//! **Milestone-2 limitation:** the private key is a plain file (owner-only permissions on Unix; on
//! Windows it inherits your profile folder's ACL). PROTOCOL.md section 5 calls for the OS credential
//! store (DPAPI / Credential Manager); that replaces this file before anyone relies on the tool.

use anyhow::{bail, Context, Result};
use otp_from_phone_proto::noise::{Keypair, PublicKey};
use std::fs;
use std::path::PathBuf;

pub struct Store {
    dir: PathBuf,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex32(s: &str) -> Result<[u8; 32]> {
    let s = s.trim();
    if s.len() != 64 || !s.is_ascii() {
        bail!("expected 64 hex characters");
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).context("not hex")?;
    }
    Ok(out)
}

/// The folder's earlier names, newest first (also used for the install folder).
pub const LEGACY_DIRS: [&str; 2] = ["otp-from-phone", "otpble"];

/// Carry the laptop's identity and pairing over from the old folder (copied, not moved: an old
/// daemon may still have files open there). Writes into a temporary folder first, so a failure
/// leaves nothing half-copied.
fn copy_keys(from: &std::path::Path, to: &std::path::Path) -> Result<()> {
    let tmp = to.with_extension("partial");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if entry.file_type()?.is_file() && !RUN_FILES.iter().any(|f| name == *f) {
            fs::copy(entry.path(), tmp.join(&name))?;
        }
    }
    fs::rename(&tmp, to)?;
    println!("Moved this laptop's keys and pairing to {}", to.display());
    Ok(())
}

/// Short, comparable fingerprint of a public key (first 8 bytes, hex, grouped).
pub fn fingerprint(k: &PublicKey) -> String {
    k[..8].chunks(2).map(hex).collect::<Vec<_>>().join("-")
}

/// Files that belong to one run of the daemon, not worth carrying over from the old folder.
const RUN_FILES: [&str; 3] = ["daemon.json", "daemon.lock", "daemon.log"];

fn config_base() -> Result<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .context("cannot locate a config directory (APPDATA / XDG_CONFIG_HOME / HOME)")
}

impl Store {
    pub fn open() -> Result<Self> {
        let base = config_base()?;
        let dir = base.join("otp_from_phone");
        if !dir.exists() {
            if let Some(legacy) = LEGACY_DIRS.iter().map(|d| base.join(d)).find(|d| d.is_dir()) {
                copy_keys(&legacy, &dir).with_context(|| format!("move the keys from {}", legacy.display()))?;
            }
        }
        fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        Ok(Self { dir })
    }

    /// Folders used under the project's earlier names that are still there.
    pub fn legacy_dirs() -> Vec<PathBuf> {
        let Ok(base) = config_base() else { return Vec::new() };
        LEGACY_DIRS.iter().map(|d| base.join(d)).filter(|d| d.is_dir()).collect()
    }

    pub fn path(&self) -> &std::path::Path {
        &self.dir
    }

    /// This laptop's long-term key pair, created on first use.
    pub fn identity(&self) -> Result<Keypair> {
        let f = self.dir.join("identity.key");
        if f.exists() {
            let s = fs::read_to_string(&f).context("read identity.key")?;
            return Ok(Keypair::from_private(unhex32(&s).context("identity.key is corrupt")?));
        }
        let kp = Keypair::generate()?;
        fs::write(&f, hex(&kp.private_bytes())).context("write identity.key")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&f, fs::Permissions::from_mode(0o600))?;
        }
        println!("Created a new laptop identity in {}", f.display());
        println!("NOTE: the private key is stored as a plain file for now (see store.rs).");
        Ok(kp)
    }

    pub fn phone(&self) -> Result<Option<PublicKey>> {
        let f = self.dir.join("phone.pub");
        if !f.exists() {
            return Ok(None);
        }
        Ok(Some(unhex32(&fs::read_to_string(&f)?).context("phone.pub is corrupt")?))
    }

    pub fn save_phone(&self, k: &PublicKey) -> Result<()> {
        fs::write(self.dir.join("phone.pub"), hex(k)).context("write phone.pub")
    }

    pub fn forget_phone(&self) -> Result<()> {
        let f = self.dir.join("phone.pub");
        if f.exists() {
            fs::remove_file(f)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip_and_fingerprint() {
        let k = [0xABu8; 32];
        assert_eq!(unhex32(&hex(&k)).unwrap(), k);
        assert!(unhex32("zz").is_err());
        assert!(unhex32(&"g".repeat(64)).is_err());
        assert_eq!(fingerprint(&k), "abab-abab-abab-abab");
    }

    #[test]
    fn keys_move_from_the_old_folder_without_run_files() {
        let base = std::env::temp_dir().join(format!("otp_from_phone_store_test-{}", std::process::id()));
        let (old, new) = (base.join("old"), base.join("new"));
        fs::create_dir_all(old.join("chrome")).unwrap();
        fs::write(old.join("identity.key"), "aa").unwrap();
        fs::write(old.join("phone.pub"), "bb").unwrap();
        fs::write(old.join("daemon.log"), "log").unwrap();
        copy_keys(&old, &new).unwrap();
        assert_eq!(fs::read_to_string(new.join("identity.key")).unwrap(), "aa");
        assert_eq!(fs::read_to_string(new.join("phone.pub")).unwrap(), "bb");
        assert!(!new.join("daemon.log").exists() && !new.join("chrome").exists());
        assert!(old.join("identity.key").exists(), "copied, not moved");
        fs::remove_dir_all(&base).unwrap();
    }
}
