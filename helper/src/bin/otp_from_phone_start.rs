//! Starts the helper's background daemon at sign-in, so the phone link is usually up before the
//! first click (`setup` registers this under HKCU\...\Run). A Windows GUI program, so signing in
//! shows no console window; it runs `otp_from_phone_helper start` (also without a window) and exits.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::Command;

fn main() {
    let Ok(me) = std::env::current_exe() else { return };
    let helper = me.with_file_name(if cfg!(windows) { "otp_from_phone_helper.exe" } else { "otp_from_phone_helper" });
    let mut cmd = Command::new(helper);
    cmd.arg("start");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd.status();
}
