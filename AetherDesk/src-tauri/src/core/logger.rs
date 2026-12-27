//! Professional, session-oriented levelled logger for AetherDesk.
//!
//! # Architectural Overview
//! Mirrors AetherDLL's session logging architecture (`Logger.h` / `Logger.cpp`),
//! providing full-lifecycle traceability across AetherDesk (`desk.log`) and
//! AetherDLL (`main.log`).
//!
//! # Key Features
//! - **Session Rotation**: On startup, rotates `desk.log` → `desk.log.last`,
//!   guaranteeing a clean log per session while preserving crash forensics.
//! - **High-Precision Timestamps**: Formatted as `[YYYY-MM-DD HH:MM:SS.mmm]`
//!   with PID and TID, allowing chronological merging with AetherDLL session logs.
//! - **Per-Session Deduplication**: `write_once` and `log_once!` prevent log spam
//!   during high-frequency background operations (e.g., IPC checks, process scans).
//! - **Antivirus-Resilient I/O**: Stored inside `<install_root>\AetherData\logs\`,
//!   inheriting existing Windows Defender folder exclusions for portable mode.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const STARTUP_LOG_TOKEN: &str = "Z8L2Q5N6";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum LogLevel {
    Trace = 0,
    Debug = 1,
    Info = 2,
    Warn = 3,
    Error = 4,
    Off = 5,
}

impl LogLevel {
    pub fn tag(&self) -> &'static str {
        match self {
            LogLevel::Trace => "TRACE",
            LogLevel::Debug => "DEBUG",
            LogLevel::Info => "INFO ",
            LogLevel::Warn => "WARN ",
            LogLevel::Error => "ERROR",
            LogLevel::Off => "OFF  ",
        }
    }
}

pub struct Logger {
    file: Option<File>,
    log_path: PathBuf,
    dedup_set: HashSet<String>,
    min_level: LogLevel,
}

static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();

/// Formats local time as `YYYY-MM-DD HH:MM:SS.mmm` using Windows `GetLocalTime`.
///
/// The date is part of the contract, not decoration: the merged "All" view sorts
/// lines on this bracket and an exported bundle is read next to other Windows
/// logs, so a bare `HH:MM:SS` cannot be ordered across midnight.
#[cfg(target_os = "windows")]
fn format_timestamp_ms() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: SYSTEMTIME is a plain Windows FFI struct, so zero initialization is valid before GetLocalTime fills it.
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: st is valid writable storage with the SYSTEMTIME layout required by GetLocalTime.
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

#[cfg(not(target_os = "windows"))]
fn format_timestamp_ms() -> String {
    "1970-01-01 00:00:00.000".to_string()
}

/// Helper that formats an AppID with its game name in parentheses:
/// e.g. `AppID 4145350 (Spider-Man)`
pub fn format_appid(app_id: u32) -> String {
    let name = crate::steam::app_names::get_cached_game_name(app_id);
    format!("AppID {} ({})", app_id, name)
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(f) => f.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

pub fn parse_level(s: &str, fallback: LogLevel) -> LogLevel {
    match s.trim().to_ascii_lowercase().as_str() {
        "trace" => LogLevel::Trace,
        "debug" => LogLevel::Debug,
        "info" => LogLevel::Info,
        "warn" => LogLevel::Warn,
        "error" => LogLevel::Error,
        "off" => LogLevel::Off,
        _ => fallback,
    }
}

pub fn set_level(level: LogLevel) {
    if let Some(mutex) = LOGGER.get() {
        if let Ok(mut logger) = mutex.lock() {
            logger.min_level = level;
            if level == LogLevel::Off {
                logger.file = None;
            } else if logger.file.is_none() && !logger.log_path.as_os_str().is_empty() {
                if let Some(parent) = logger.log_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                logger.file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&logger.log_path)
                    .ok();
            }
        }
    }
}

pub fn set_level_from_str(s: &str) {
    let level = parse_level(s, LogLevel::Info);
    set_level(level);
}

/// Computes a stable numeric Thread ID for log correlation.
fn current_thread_id() -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    std::thread::current().id().hash(&mut hasher);
    hasher.finish() % 99999
}

/// Log file for an explicit install root.
///
/// The `--apply-update` helper runs from a copy in `%TEMP%`, where
/// `LocalAppPaths::install_root()` resolves to the copy's folder: the helper has
/// to name the installation it is updating, or its lines land in a directory
/// nobody looks at.
pub fn log_file_for_root(root: &Path) -> PathBuf {
    crate::core::paths::LocalAppPaths::data_root_for_root(root)
        .join("logs")
        .join("desk.log")
}

/// Opens the log of `root` in append mode without rotating it. The helper
/// process must not rotate away the lines the running instance just wrote.
pub fn init_at(root: &Path) {
    let log_path = log_file_for_root(root);
    if let Some(log_dir) = log_path.parent() {
        let _ = std::fs::create_dir_all(log_dir);
    }

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .ok();

    let logger = Logger {
        file,
        log_path,
        dedup_set: HashSet::new(),
        min_level: LogLevel::Trace,
    };

    let _ = LOGGER.set(Mutex::new(logger));

    write(
        LogLevel::Info,
        "lifecycle",
        &format!(
            "[{}] AetherDesk session started (version: {}, PID: {})",
            STARTUP_LOG_TOKEN,
            env!("CARGO_PKG_VERSION"),
            std::process::id()
        ),
    );
}

/// Initializes the global session logger, rotating `desk.log` → `desk.log.last`.
/// Default logging level is always `Trace` (not modifiable by settings).
pub fn init(_app: &tauri::AppHandle) {
    let install_root = crate::core::paths::LocalAppPaths::install_root();
    let log_path = log_file_for_root(&install_root);
    let log_dir = log_path.parent().map(Path::to_path_buf);

    if let Some(log_dir) = log_dir.as_deref() {
        let _ = std::fs::create_dir_all(log_dir);
    }

    if log_path.exists() {
        let backup_path = log_path.with_file_name("desk.log.last");
        let _ = std::fs::remove_file(&backup_path);
        let _ = std::fs::rename(&log_path, &backup_path);
    }

    init_at(&install_root);
}

/// Builds one log line without the trailing newline.
///
/// Single owner of the line shape in this half: `[date] [PID] [TID] [LEVEL] [Module] message`.
/// `commands/logs.rs` merges this with `main.log` and the UCO2 log on the first
/// bracket, and the DLL emits the same shape without the PID.
fn format_line(level: LogLevel, module: &str, msg: &str) -> String {
    format!(
        "[{}] [PID:{:05}] [TID:{:05}] [{}] [{:<10}] {}",
        format_timestamp_ms(),
        std::process::id(),
        current_thread_id(),
        level.tag(),
        capitalize_first(module),
        msg
    )
}

/// Core log writer. Formats timestamp, process/thread identity, level, module tag,
/// and message body, emitting to both console and `desk.log`.
// Logger sink writes formatted records directly to console.
#[allow(clippy::print_stderr, clippy::print_stdout)]
pub fn write(level: LogLevel, module: &str, msg: &str) {
    let Some(mutex) = LOGGER.get() else {
        // Fallback before init()
        eprintln!("{}", format_line(level, module, msg));
        return;
    };

    let Ok(mut logger) = mutex.lock() else {
        return;
    };
    if level < logger.min_level {
        return;
    }

    let mut formatted = format_line(level, module, msg);
    formatted.push('\n');

    print!("{}", formatted);
    if let Some(file) = &mut logger.file {
        let _ = file.write_all(formatted.as_bytes());
        let _ = file.flush();
    }
}

/// Deduplicating writer. Emits a unique `(module, msg)` signature at most once
/// per session or until `reset_session_dedup()` is called.
///
/// Cross-platform API, but its only current caller — `desk_log_info_once!`
/// inside `migration::ensure_start_menu_shortcut` — is Windows-only, so a
/// non-Windows build never links it. The loudest possible fix (gating this
/// function to Windows) would be wrong: nothing here is platform-specific, and
/// the two exported macros would then silently stop compiling outside Windows.
/// The dedup state it operates on (`LOGGER.dedup_set`) stays live everywhere
/// through `reset_session_dedup()`, so this is an unreferenced entry point, not
/// dead machinery.
#[allow(dead_code)]
pub fn write_once(level: LogLevel, module: &str, msg: &str) {
    let Some(mutex) = LOGGER.get() else {
        write(level, module, msg);
        return;
    };

    let key = format!("{}|{}", module, msg);
    {
        let Ok(mut logger) = mutex.lock() else {
            return;
        };
        if logger.dedup_set.contains(&key) {
            return;
        }
        logger.dedup_set.insert(key);
    }

    write(level, module, msg);
}

/// Clears the per-session deduplication set. Call when a new game session begins.
pub fn reset_session_dedup() {
    if let Some(mutex) = LOGGER.get() {
        if let Ok(mut logger) = mutex.lock() {
            logger.dedup_set.clear();
        }
    }
}

/// Reads trailing log lines from `desk.log` for UI presentation.
///
/// Reads only a bounded window from the end of the file instead of loading
/// it whole: enough bytes for `tail_lines` typical lines, capped so a
/// multi-GB log can never OOM the backend on a 2.5s poll.
pub fn read_tail_lines(tail_lines: usize) -> Result<Vec<String>, String> {
    let log_path = crate::core::paths::LocalAppPaths::data_root()
        .join("logs")
        .join("desk.log");
    if !log_path.exists() {
        return Ok(Vec::new());
    }
    tail_file_lines(&log_path, tail_lines)
}

/// Last `limit` lines of the file at `path`, read from the end.
///
/// Missing file → empty vec (first run). The byte window scales with `limit`
/// (`limit` × 1 KiB, min 64 KiB, max 8 MiB) and conversion is lossy from the
/// first newline, so a huge file or invalid UTF-8 can never blow up memory
/// or fail the read.
pub fn tail_file_lines(path: &Path, limit: usize) -> Result<Vec<String>, String> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut file =
        File::open(path).map_err(|e| format!("Failed to open log file {}: {e}", path.display()))?;
    let length = file
        .metadata()
        .map_err(|e| format!("Failed to stat log file {}: {e}", path.display()))?
        .len();
    if length == 0 {
        return Ok(Vec::new());
    }
    let window = (limit as u64)
        .saturating_mul(1024)
        .clamp(64 * 1024, 8 * 1024 * 1024)
        .min(length);
    let skipped = length - window;
    file.seek(std::io::SeekFrom::End(-(window as i64)))
        .map_err(|e| format!("Failed to seek log file {}: {e}", path.display()))?;
    let mut buf = Vec::with_capacity(window as usize);
    file.read_to_end(&mut buf)
        .map_err(|e| format!("Failed to read log file {}: {e}", path.display()))?;
    // When the window cut the file, it may start mid-line (or mid-UTF-8
    // sequence): resume from the first newline so only whole lines return.
    // A fully-read file starts at offset 0 and keeps its first line.
    let start = if skipped == 0 {
        0
    } else {
        buf.iter()
            .position(|&b| b == b'\n')
            .map(|pos| pos + 1)
            .unwrap_or(0)
    };
    let text = String::from_utf8_lossy(&buf[start..]);
    let lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    if lines.len() <= limit {
        Ok(lines)
    } else {
        Ok(lines[lines.len() - limit..].to_vec())
    }
}

/// Clears the current session log and resets the deduplication set.
pub fn clear_current_log() {
    if let Some(mutex) = LOGGER.get() {
        if let Ok(mut logger) = mutex.lock() {
            logger.dedup_set.clear();
            if let Ok(file) = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&logger.log_path)
            {
                logger.file = Some(file);
            }
        }
    }

    write(
        LogLevel::Info,
        "lifecycle",
        "Session log cleared by user command.",
    );
}

// ---------------------------------------------------------------------------
// Convenience macros matching AetherDLL level conventions
// ---------------------------------------------------------------------------

#[macro_export]
macro_rules! desk_log_trace {
    ($mod:expr, $($arg:tt)*) => {
        $crate::core::logger::write($crate::core::logger::LogLevel::Trace, $mod, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! desk_log_debug {
    ($mod:expr, $($arg:tt)*) => {
        $crate::core::logger::write($crate::core::logger::LogLevel::Debug, $mod, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! desk_log_info {
    ($mod:expr, $($arg:tt)*) => {
        $crate::core::logger::write($crate::core::logger::LogLevel::Info, $mod, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! desk_log_warn {
    ($mod:expr, $($arg:tt)*) => {
        $crate::core::logger::write($crate::core::logger::LogLevel::Warn, $mod, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! desk_log_error {
    ($mod:expr, $($arg:tt)*) => {
        $crate::core::logger::write($crate::core::logger::LogLevel::Error, $mod, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! desk_log_info_once {
    ($mod:expr, $($arg:tt)*) => {
        $crate::core::logger::write_once($crate::core::logger::LogLevel::Info, $mod, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! desk_log_warn_once {
    ($mod:expr, $($arg:tt)*) => {
        $crate::core::logger::write_once($crate::core::logger::LogLevel::Warn, $mod, &format!($($arg)*))
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Every line must start with an absolute local date: the merged "All" view
    /// sorts on the first bracket (`commands/logs.rs::sort_key`) and an exported
    /// bundle is placed in time next to Windows' own logs. A bare `HH:MM:SS`
    /// silently breaks both across midnight.
    #[test]
    fn formatted_line_carries_an_absolute_date_and_the_shared_shape() {
        let line = format_line(LogLevel::Info, "store", "hello 42");
        let stamp = &line[1..24];
        assert_eq!(stamp.len(), 23, "timestamp is not fixed width: {line}");
        for (index, expected) in [
            (4, '-'),
            (7, '-'),
            (10, ' '),
            (13, ':'),
            (16, ':'),
            (19, '.'),
        ] {
            assert_eq!(
                stamp.as_bytes()[index] as char,
                expected,
                "unexpected timestamp shape: {stamp}"
            );
        }
        for index in [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18, 20, 21, 22] {
            assert!(
                stamp.as_bytes()[index].is_ascii_digit(),
                "unexpected timestamp shape: {stamp}"
            );
        }
        assert!(line.contains("] [PID:"), "missing PID: {line}");
        assert!(line.contains("] [TID:"), "missing TID: {line}");
        assert!(line.contains("] [INFO ] ["), "missing level tag: {line}");
        assert!(line.ends_with("hello 42"), "message not last: {line}");
    }

    fn write_lines(path: &Path, count: usize) {
        let mut file = File::create(path).unwrap();
        for i in 0..count {
            writeln!(file, "[2026-01-01 00:00:00.000] line {i:06}").unwrap();
        }
    }

    #[test]
    fn tail_returns_exactly_the_last_lines_of_a_large_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.log");
        write_lines(&path, 5_000);
        let lines = tail_file_lines(&path, 100).unwrap();
        assert_eq!(lines.len(), 100);
        assert!(lines[0].ends_with("line 004900"), "got: {}", lines[0]);
        assert!(lines[99].ends_with("line 004999"), "got: {}", lines[99]);
    }

    #[test]
    fn tail_caps_memory_on_files_bigger_than_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge.log");
        write_lines(&path, 200_000); // ~10 MB, over the 8 MiB window
        let lines = tail_file_lines(&path, 100).unwrap();
        assert_eq!(lines.len(), 100);
        assert!(lines[99].ends_with("line 199999"), "got: {}", lines[99]);
    }

    #[test]
    fn tail_handles_empty_limit_and_invalid_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bin.log");
        let mut file = File::create(&path).unwrap();
        file.write_all(b"ok line\n\xff\xfe broken \x80 bytes\nlast\n")
            .unwrap();
        drop(file);
        assert!(tail_file_lines(&path, 0).unwrap().is_empty());
        let lines = tail_file_lines(&path, 10).unwrap();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "ok line");
        assert_eq!(lines[2], "last");
        assert!(tail_file_lines(&dir.path().join("missing.log"), 10).is_err());
    }
}
