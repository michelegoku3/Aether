//! Shared child-process helpers for background Windows sidecars.

use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// Win32 process creation flag that suppresses console windows.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Forcefully terminates `pid` (and its child tree on Windows).
#[cfg(windows)]
pub fn terminate_pid(pid: u32) {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null());
    cmd.creation_flags(CREATE_NO_WINDOW);
    let _ = cmd.output();
}

/// Forcefully terminates `pid`.
#[cfg(not(windows))]
pub fn terminate_pid(pid: u32) {
    let _ = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .stdin(Stdio::null())
        .output();
}
