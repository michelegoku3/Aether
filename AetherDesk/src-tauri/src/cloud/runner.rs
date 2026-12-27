//! Mockable process runner for external Cloud Saves sidecars (`ludusavi`, `rclone`).
//!
//! Every child process on Windows is spawned with `CREATE_NO_WINDOW` so background
//! syncs and UI actions never flash a console window.

use once_cell::sync::Lazy;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// Win32 process creation flag that suppresses console windows.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Global handle for cancelling an in-flight cloud sync sidecar process.
static ACTIVE_SYNC_CHILD: Lazy<Mutex<Option<u32>>> = Lazy::new(|| Mutex::new(None));
static SYNC_CANCELLED: AtomicBool = AtomicBool::new(false);

/// Serializes unit tests that mutate or depend on `SYNC_CANCELLED`.
#[cfg(test)]
pub(crate) static SYNC_CANCEL_TEST_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

/// Resets the cloud sync cancellation flag before starting a new sync run.
pub fn reset_sync_cancel() {
    SYNC_CANCELLED.store(false, Ordering::SeqCst);
}

/// Returns true when the user has requested cancellation of the active cloud sync.
pub fn is_sync_cancelled() -> bool {
    SYNC_CANCELLED.load(Ordering::SeqCst)
}

/// Requests cancellation of any active cloud sync process and terminates its process tree.
pub fn cancel_active_sync_process() -> bool {
    SYNC_CANCELLED.store(true, Ordering::SeqCst);
    let pid = ACTIVE_SYNC_CHILD.lock().ok().and_then(|guard| *guard);
    if let Some(pid) = pid {
        crate::desk_log_info!("cloud", "Cancelling active cloud sync process (pid={pid})");
        terminate_sync_pid(pid);
        return true;
    }
    false
}

#[cfg(windows)]
fn terminate_sync_pid(pid: u32) {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null());
    cmd.creation_flags(CREATE_NO_WINDOW);
    let _ = cmd.output();
}

#[cfg(not(windows))]
fn terminate_sync_pid(pid: u32) {
    let _ = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .stdin(Stdio::null())
        .output();
}

struct ActiveSyncChildGuard;

impl Drop for ActiveSyncChildGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = ACTIVE_SYNC_CHILD.lock() {
            *guard = None;
        }
    }
}

enum StreamLine {
    Stdout(String),
    Stderr(String),
}

/// Captured output from a completed child process invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    pub status_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl ProcessOutput {
    pub fn success(&self) -> bool {
        self.status_code == Some(0)
    }
}

/// Abstraction over child-process execution so sidecar adapters can be unit-tested
/// deterministically without spawning real binaries.
pub trait ProcessRunner: Send + Sync {
    fn run(
        &self,
        program: &Path,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<ProcessOutput, String>;

    /// Executes a command while piping `stdin_data` to standard input so
    /// secrets never have to be passed on the process command line.
    fn run_with_stdin(
        &self,
        program: &Path,
        args: &[String],
        cwd: Option<&Path>,
        _stdin_data: &[u8],
    ) -> Result<ProcessOutput, String> {
        self.run(program, args, cwd)
    }

    /// Executes a command while streaming each stdout/stderr line to `on_line`.
    fn run_streaming(
        &self,
        program: &Path,
        args: &[String],
        cwd: Option<&Path>,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<ProcessOutput, String> {
        let output = self.run(program, args, cwd)?;
        for line in output.stderr.lines().chain(output.stdout.lines()) {
            on_line(line);
        }
        Ok(output)
    }
}

/// Production runner backed by `std::process::Command`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemProcessRunner;

impl ProcessRunner for SystemProcessRunner {
    fn run(
        &self,
        program: &Path,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<ProcessOutput, String> {
        let mut cmd = Command::new(program);
        cmd.args(args).stdin(Stdio::null());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let output = cmd
            .output()
            .map_err(|e| format!("Failed to spawn {}: {e}", program.display()))?;

        Ok(ProcessOutput {
            status_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn run_with_stdin(
        &self,
        program: &Path,
        args: &[String],
        cwd: Option<&Path>,
        stdin_data: &[u8],
    ) -> Result<ProcessOutput, String> {
        use std::io::Write;

        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn {}: {e}", program.display()))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(stdin_data)
                .map_err(|e| format!("Failed to write stdin for {}: {e}", program.display()))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|e| format!("Failed to wait on {}: {e}", program.display()))?;

        Ok(ProcessOutput {
            status_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn run_streaming(
        &self,
        program: &Path,
        args: &[String],
        cwd: Option<&Path>,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<ProcessOutput, String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn {}: {e}", program.display()))?;

        let pid = child.id();
        if let Ok(mut guard) = ACTIVE_SYNC_CHILD.lock() {
            *guard = Some(pid);
        }
        let _active_guard = ActiveSyncChildGuard;

        // Close the race window if cancellation arrived while spawning.
        if is_sync_cancelled() {
            terminate_sync_pid(pid);
        }

        let (tx, rx) = mpsc::channel::<StreamLine>();

        // Drain stdout and stderr concurrently so pipe buffers never fill and deadlock.
        let stdout_handle = child.stdout.take().map(|pipe| {
            let tx_out = tx.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(pipe);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let text = String::from_utf8_lossy(&buf).into_owned();
                            if tx_out.send(StreamLine::Stdout(text)).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
        });

        let stderr_handle = child.stderr.take().map(|pipe| {
            let tx_err = tx.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(pipe);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let text = String::from_utf8_lossy(&buf).into_owned();
                            if tx_err.send(StreamLine::Stderr(text)).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
        });

        drop(tx);

        let mut stdout = String::new();
        let mut stderr = String::new();
        while let Ok(line) = rx.recv() {
            match line {
                StreamLine::Stdout(text) => {
                    on_line(text.trim_end_matches(['\r', '\n']));
                    stdout.push_str(&text);
                }
                StreamLine::Stderr(text) => {
                    on_line(text.trim_end_matches(['\r', '\n']));
                    stderr.push_str(&text);
                }
            }
        }

        if let Some(handle) = stdout_handle {
            let _ = handle.join();
        }
        if let Some(handle) = stderr_handle {
            let _ = handle.join();
        }

        let status = child
            .wait()
            .map_err(|e| format!("Failed while waiting for {}: {e}", program.display()))?;

        Ok(ProcessOutput {
            status_code: status.code(),
            stdout,
            stderr,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_cancel_flag_resets_and_sets_cleanly() {
        let _lock = SYNC_CANCEL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        reset_sync_cancel();
        assert!(!is_sync_cancelled());
        // No active child registered; flag is still set and returns false.
        assert!(!cancel_active_sync_process());
        assert!(is_sync_cancelled());
        reset_sync_cancel();
        assert!(!is_sync_cancelled());
    }
}
