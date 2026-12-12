//! On-demand Windows UAC elevation helpers.
//!
//! AetherDesk runs as `asInvoker` (unelevated) by default. Operations that
//! strictly require administrator privileges (Windows Defender exclusions) or
//! encounter a protected resource (elevated third-party patch installers,
//! read-only Steam/Program Files folders, elevated Steam processes) use these
//! primitives to request elevation only when needed.

use std::path::Path;
use std::time::Duration;

/// CLI flag passed to a freshly elevated AetherDesk instance so it waits for
/// the unelevated parent to release the single-instance lock before starting.
pub const WAIT_PID_ARG: &str = "--wait-pid";

/// Maximum time a relaunched elevated instance waits for its parent to exit.
pub const RELAUNCH_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Outcome error for an on-demand elevated execution.
#[derive(Debug, PartialEq, Eq)]
pub enum ElevationError {
    /// The user declined the UAC prompt (`ERROR_CANCELLED`).
    Cancelled,
    /// The elevated child was still running when the caller's budget expired.
    TimedOut(Duration),
    /// Shell execution or handle waiting failed for another OS reason.
    Failed(String),
}

impl std::fmt::Display for ElevationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "administrator elevation was cancelled"),
            Self::TimedOut(budget) => write!(f, "elevated process did not exit within {budget:?}"),
            Self::Failed(reason) => write!(f, "{reason}"),
        }
    }
}

/// Returns `true` when the current process token is elevated (Administrator).
#[cfg(target_os = "windows")]
pub fn is_elevated() -> bool {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token: HANDLE = null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo-handle that does not need to
    // be closed; OpenProcessToken writes a valid handle into `token` on success.
    let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if opened == 0 || token.is_null() {
        return false;
    }

    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut returned_len: u32 = 0;
    let buf_size = u32::try_from(size_of::<TOKEN_ELEVATION>()).unwrap_or(0);
    // SAFETY: `token` is a valid queryable handle, `elevation` is a properly
    // aligned output struct of size `buf_size`, and `returned_len` is valid.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast::<c_void>(),
            buf_size,
            &mut returned_len,
        )
    };
    // SAFETY: `token` was opened by OpenProcessToken above and is owned here.
    unsafe {
        CloseHandle(token);
    }

    ok != 0 && elevation.TokenIsElevated != 0
}

#[cfg(not(target_os = "windows"))]
pub fn is_elevated() -> bool {
    false
}

/// Runs `exe` with the `"runas"` UAC verb and waits for it to finish, returning
/// its process exit code.
///
/// When `timeout` elapses while the child is still alive, the handle is closed
/// and `ElevationError::TimedOut` is returned without terminating the child
/// (matching interactive patch installer semantics).
#[cfg(target_os = "windows")]
pub fn run_elevated(
    exe: &Path,
    args: &str,
    working_dir: Option<&Path>,
    hidden: bool,
    timeout: Option<Duration>,
) -> Result<u32, ElevationError> {
    use std::mem::{size_of, zeroed};
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_CANCELLED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, WaitForSingleObject, INFINITE,
    };
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNORMAL};

    let verb_w = encode_wide_null("runas");
    let file_w = encode_wide_null(&exe.to_string_lossy());
    let params_w = (!args.is_empty()).then(|| encode_wide_null(args));
    let dir_w = working_dir.map(|dir| encode_wide_null(&dir.to_string_lossy()));

    // SAFETY: SHELLEXECUTEINFOW is a plain Win32 C struct where all-zero is a
    // valid initial state before populating `cbSize` and pointer fields.
    let mut info: SHELLEXECUTEINFOW = unsafe { zeroed() };
    info.cbSize = u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0);
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb_w.as_ptr();
    info.lpFile = file_w.as_ptr();
    info.lpParameters = params_w.as_ref().map_or(null(), Vec::as_ptr);
    info.lpDirectory = dir_w.as_ref().map_or(null(), Vec::as_ptr);
    info.nShow = if hidden { SW_HIDE } else { SW_SHOWNORMAL };

    // SAFETY: All wide-string buffers (`verb_w`, `file_w`, `params_w`, `dir_w`)
    // remain alive for the entire duration of the ShellExecuteExW call.
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        // SAFETY: GetLastError has no preconditions and returns the calling
        // thread's last Win32 error code.
        let code = unsafe { GetLastError() };
        if code == ERROR_CANCELLED {
            return Err(ElevationError::Cancelled);
        }
        return Err(ElevationError::Failed(format!(
            "ShellExecuteExW failed (os error {code})"
        )));
    }

    if info.hProcess.is_null() {
        return Ok(0);
    }

    let wait_ms = match timeout {
        Some(dur) => u32::try_from(dur.as_millis()).unwrap_or(u32::MAX - 1),
        None => INFINITE,
    };

    // SAFETY: `info.hProcess` is a valid process handle returned by
    // ShellExecuteExW with SEE_MASK_NOCLOSEPROCESS.
    let wait_result = unsafe { WaitForSingleObject(info.hProcess, wait_ms) };
    let outcome = if wait_result == WAIT_OBJECT_0 {
        let mut exit_code: u32 = 0;
        // SAFETY: `info.hProcess` is valid and has signalled termination.
        let got = unsafe { GetExitCodeProcess(info.hProcess, &mut exit_code) };
        if got != 0 {
            Ok(exit_code)
        } else {
            // SAFETY: GetLastError has no preconditions.
            let code = unsafe { GetLastError() };
            Err(ElevationError::Failed(format!(
                "GetExitCodeProcess failed (os error {code})"
            )))
        }
    } else if wait_result == WAIT_TIMEOUT {
        Err(ElevationError::TimedOut(
            timeout.unwrap_or(Duration::from_secs(0)),
        ))
    } else {
        // SAFETY: GetLastError has no preconditions.
        let code = unsafe { GetLastError() };
        Err(ElevationError::Failed(format!(
            "WaitForSingleObject failed (os error {code})"
        )))
    };

    // SAFETY: We own `info.hProcess` from SEE_MASK_NOCLOSEPROCESS and close it
    // on every exit path.
    unsafe {
        CloseHandle(info.hProcess);
    }

    outcome
}

#[cfg(not(target_os = "windows"))]
pub fn run_elevated(
    _exe: &Path,
    _args: &str,
    _working_dir: Option<&Path>,
    _hidden: bool,
    _timeout: Option<Duration>,
) -> Result<u32, ElevationError> {
    Err(ElevationError::Failed("unsupported platform".to_string()))
}

/// Spawns a new elevated copy of `exe` passing `--wait-pid <wait_pid>` so the
/// new instance waits for the current unelevated process to exit before
/// acquiring the single-instance lock.
#[cfg(target_os = "windows")]
pub fn spawn_elevated_relaunch(exe: &Path, wait_pid: u32) -> Result<(), ElevationError> {
    use std::mem::{size_of, zeroed};
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_CANCELLED};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb_w = encode_wide_null("runas");
    let file_w = encode_wide_null(&exe.to_string_lossy());
    let params = format!("{WAIT_PID_ARG} {wait_pid}");
    let params_w = encode_wide_null(&params);
    let dir_w = exe
        .parent()
        .map(|dir| encode_wide_null(&dir.to_string_lossy()));

    // SAFETY: SHELLEXECUTEINFOW is a plain Win32 C struct where all-zero is a
    // valid initial state.
    let mut info: SHELLEXECUTEINFOW = unsafe { zeroed() };
    info.cbSize = u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0);
    info.fMask = SEE_MASK_NOASYNC;
    info.lpVerb = verb_w.as_ptr();
    info.lpFile = file_w.as_ptr();
    info.lpParameters = params_w.as_ptr();
    info.lpDirectory = dir_w.as_ref().map_or(null(), Vec::as_ptr);
    info.nShow = SW_SHOWNORMAL;

    // SAFETY: All wide-string buffers live across the ShellExecuteExW call.
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        // SAFETY: GetLastError has no preconditions.
        let code = unsafe { GetLastError() };
        if code == ERROR_CANCELLED {
            return Err(ElevationError::Cancelled);
        }
        return Err(ElevationError::Failed(format!(
            "ShellExecuteExW failed (os error {code})"
        )));
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn spawn_elevated_relaunch(_exe: &Path, _wait_pid: u32) -> Result<(), ElevationError> {
    Err(ElevationError::Failed("unsupported platform".to_string()))
}

/// Parses `--wait-pid <pid>` from CLI arguments, returning `Some(pid)` when
/// present and valid.
pub fn parse_wait_pid_arg<I, S>(args: I) -> Option<u32>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg.as_ref() == WAIT_PID_ARG {
            return iter.next()?.as_ref().parse::<u32>().ok().filter(|&p| p > 0);
        }
    }
    None
}

/// Waits up to `timeout` for process `pid` to exit. Best-effort: if the process
/// already exited or cannot be opened, returns immediately.
#[cfg(target_os = "windows")]
pub fn wait_for_parent_pid(pid: u32, timeout: Duration) {
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };

    // SAFETY: OpenProcess with PROCESS_SYNCHRONIZE is safe for any PID; null
    // means the process is already gone or inaccessible.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, FALSE, pid) };
    if handle.is_null() {
        return;
    }
    let wait_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: `handle` is a valid non-null process handle with SYNCHRONIZE.
    unsafe {
        WaitForSingleObject(handle, wait_ms);
        CloseHandle(handle);
    }
}

#[cfg(not(target_os = "windows"))]
pub fn wait_for_parent_pid(_pid: u32, _timeout: Duration) {}

/// Returns `true` when `error` is Windows `ERROR_ELEVATION_REQUIRED` (740),
/// raised by `CreateProcess` when launching an executable whose manifest
/// requires administrator privileges from an unelevated process.
pub fn is_elevation_required_io_error(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(740)
}

/// Returns `true` when `error` represents a filesystem/process access denial.
pub fn is_permission_denied_io_error(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(5)
}

#[cfg(target_os = "windows")]
fn encode_wide_null(value: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_wait_pid_extracts_positive_pid() {
        assert_eq!(
            parse_wait_pid_arg(["AetherDesk.exe", "--wait-pid", "12345"]),
            Some(12345)
        );
        assert_eq!(parse_wait_pid_arg(["AetherDesk.exe"]), None);
        assert_eq!(parse_wait_pid_arg(["AetherDesk.exe", "--wait-pid"]), None);
        assert_eq!(
            parse_wait_pid_arg(["AetherDesk.exe", "--wait-pid", "0"]),
            None
        );
        assert_eq!(
            parse_wait_pid_arg(["AetherDesk.exe", "--wait-pid", "abc"]),
            None
        );
    }

    #[test]
    fn io_error_classifiers_match_expected_codes() {
        assert!(is_elevation_required_io_error(
            &std::io::Error::from_raw_os_error(740)
        ));
        assert!(!is_elevation_required_io_error(
            &std::io::Error::from_raw_os_error(5)
        ));

        assert!(is_permission_denied_io_error(&std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )));
        assert!(is_permission_denied_io_error(
            &std::io::Error::from_raw_os_error(5)
        ));
        assert!(!is_permission_denied_io_error(&std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing",
        )));
    }

    #[test]
    fn is_elevated_does_not_panic() {
        let _ = is_elevated();
    }
}
