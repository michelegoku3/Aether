//! Tauri commands for retrieving and clearing AetherDesk session logs (`desk.log`),
//! AetherDLL logs (`main.log`) and UCOnline2 logs (`uc_online2.log` in %TEMP%).

use std::path::{Path, PathBuf};

/// Lines returned when the caller does not specify a window size.
const DEFAULT_TAIL_LINES: usize = 1_000;

/// Hard ceiling for `get_recent_log_lines`: bounds the merged Vec so a single
/// IPC call cannot OOM the backend. Full-file reads stay available to the
/// export commands, which intentionally pass `usize::MAX` to the readers.
const MAX_TAIL_LINES: usize = 10_000;

fn clamp_tail_lines(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(DEFAULT_TAIL_LINES)
        .clamp(1, MAX_TAIL_LINES)
}

/// UCOnline2 writes its log to `%TEMP%\uc_online2.log` (single file, appended
/// while any UCO2 game runs).
fn uco2_log_path() -> PathBuf {
    std::env::temp_dir().join("uc_online2.log")
}

/// Removes the UCOnline2 log file. Called at AetherDesk startup so the log is
/// always clean and recreated automatically by UCO2 on the next game run.
pub fn clear_uco2_log_file() {
    let _ = std::fs::remove_file(uco2_log_path());
}

#[tauri::command]
pub async fn get_recent_log_lines(
    app: tauri::AppHandle,
    tail_lines: Option<usize>,
    source: Option<String>,
) -> Result<Vec<String>, String> {
    // Default window when the caller does not ask for a size. The Logs view
    // asks explicitly (LogView::TAIL_LINES), so this is the ceiling for any
    // other caller and the safety net for a missing argument. Clamped so no
    // IPC caller (including a DevTools console) can request an unbounded
    // vector and OOM the backend: merge_tagged allocates desk+dll+uco2.
    let limit = clamp_tail_lines(tail_lines);
    let mode = source.unwrap_or_else(|| "desk".to_string()).to_lowercase();
    tauri::async_runtime::spawn_blocking(move || read_log_lines(&app, limit, &mode))
        .await
        .map_err(|e| format!("Log read task failed: {e}"))?
}

#[tauri::command]
pub async fn clear_session_log(
    app: tauri::AppHandle,
    source: Option<String>,
) -> Result<String, String> {
    let mode = source.unwrap_or_else(|| "desk".to_string()).to_lowercase();
    tauri::async_runtime::spawn_blocking(move || clear_log_lines(&app, &mode))
        .await
        .map_err(|e| format!("Log clear task failed: {e}"))?
}

/// Synchronous read used inside `spawn_blocking` (never blocks the runtime).
fn read_log_lines(app: &tauri::AppHandle, limit: usize, mode: &str) -> Result<Vec<String>, String> {
    if mode == "dll" {
        return Ok(read_dll_tail_lines(app, limit));
    }
    if mode == "uco2" {
        return Ok(read_uco2_tail_lines(limit));
    }

    let desk_lines = crate::core::logger::read_tail_lines(limit)?;
    if mode == "desk" {
        return Ok(desk_lines);
    }

    // Both (All): tag desk lines with [DESK], DLL lines with [DLL ] and UCO2
    // lines with [UCO2], merge and sort chronologically.
    let dll_lines = read_dll_tail_lines(app, limit);
    let uco2_lines = read_uco2_tail_lines(limit);
    Ok(merge_tagged(desk_lines, dll_lines, uco2_lines, limit))
}

/// Merges the three sources' lines with [DESK]/[DLL ]/[UCO2] tags, ordered
/// chronologically, truncated to the last `limit` lines.
fn merge_tagged(
    desk_lines: Vec<String>,
    dll_lines: Vec<String>,
    uco2_lines: Vec<String>,
    limit: usize,
) -> Vec<String> {
    let mut merged = Vec::with_capacity(desk_lines.len() + dll_lines.len() + uco2_lines.len());
    for line in desk_lines {
        if let Some(pos) = line.find(']') {
            let (ts_part, rest) = line.split_at(pos + 1);
            merged.push(format!("{} [DESK]{}", ts_part, rest));
        } else {
            merged.push(format!("[DESK] {}", line));
        }
    }
    for line in dll_lines {
        if let Some(pos) = line.find(']') {
            let (ts_part, rest) = line.split_at(pos + 1);
            merged.push(format!("{} [DLL ]{}", ts_part, rest));
        } else {
            merged.push(format!("[DLL ] {}", line));
        }
    }
    for line in uco2_lines {
        if let Some(pos) = line.find(']') {
            let (ts_part, rest) = line.split_at(pos + 1);
            merged.push(format!("{} [UCO2]{}", ts_part, rest));
        } else {
            merged.push(format!("[UCO2] {}", line));
        }
    }

    merged.sort_by_key(|a| sort_key(a));

    if merged.len() <= limit {
        merged
    } else {
        merged[merged.len() - limit..].to_vec()
    }
}

/// Synchronous clear used inside `spawn_blocking`.
fn clear_log_lines(app: &tauri::AppHandle, mode: &str) -> Result<String, String> {
    if mode == "desk" || mode == "both" {
        crate::core::logger::clear_current_log();
    }
    if mode == "dll" || mode == "both" {
        clear_dll_log(app);
    }
    if mode == "uco2" || mode == "both" {
        clear_uco2_log_file();
    }
    Ok("Session log cleared.".to_string())
}

#[tauri::command]
pub fn set_session_log_level(app: tauri::AppHandle, level: String) -> Result<String, String> {
    let lower = level.trim().to_lowercase();
    if !matches!(
        lower.as_str(),
        "trace" | "debug" | "info" | "warn" | "error" | "off"
    ) {
        return Err("Unsupported log level".into());
    }
    crate::core::migration::ensure_aethercore_bridge(&app);
    for path in crate::core::presence_config::aethercore_toml_paths(&app) {
        crate::core::config_document::set_value(
            &path,
            "log",
            "level",
            toml_edit::Value::from(lower.as_str()),
        )?;
    }
    crate::core::logger::set_level_from_str(&lower);

    crate::desk_log_info!(
        "logs",
        "Set logging level to '{}' for Desk and DLL (aethercore.toml)",
        lower
    );
    Ok(format!(
        "Logging level set to '{}' for Desk and DLL.",
        lower
    ))
}

fn read_uco2_tail_lines(limit: usize) -> Vec<String> {
    let path = uco2_log_path();
    if !path.is_file() {
        return Vec::new();
    }
    // Bounded from-the-end read (see `tail_file_lines`); never fails the UI.
    // Tag normalization stays in one place (`normalize_uco2_content`).
    let lines = crate::core::logger::tail_file_lines(&path, limit).unwrap_or_default();
    if lines.is_empty() {
        return lines;
    }
    normalize_uco2_content(&lines.join("\n"))
        .lines()
        .map(str::to_string)
        .collect()
}

/// Normalizes the UCO2 log content on the AetherDesk side (without rebuilding
/// the DLL): message prefix "[UCOnline2]" -> "[UCO2]". The full timestamp
/// ("[YYYY-MM-DD HH:MM:SS.mmm]") is kept on purpose: the "both" view sorts
/// Desk and UCO2 lines together, and without the date cross-day ordering
/// would be wrong (see `sort_key`).
fn normalize_uco2_content(content: &str) -> String {
    content
        .lines()
        .map(|line| line.replace("[UCOnline2]", "[UCO2]"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Chronological sort key: the first bracket content, as-is. Every timestamp
/// is fixed-width ISO (`YYYY-MM-DD HH:MM:SS.mmm`), so lexicographic order
/// matches chronological order — across days and across sources alike.
fn sort_key(line: &str) -> String {
    line.split(']')
        .next()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim()
        .to_string()
}

fn read_dll_tail_lines(app: &tauri::AppHandle, limit: usize) -> Vec<String> {
    // `require_steam_path` gives us a validated, normalised path (or an empty
    // string if none is configured); in the empty case the candidate-dir
    // loop below simply finds no main.log and returns an empty vector.
    let steam_path = crate::core::settings::require_steam_path(app).unwrap_or_default();
    let steam_path_buf = PathBuf::from(&steam_path);
    let desk_log_dir = crate::core::paths::LocalAppPaths::data_root().join("logs");
    let install_root = crate::core::paths::LocalAppPaths::install_root();

    for dir in [
        steam_path_buf.join("aethercore"),
        steam_path_buf.join("AetherDLL"),
        steam_path_buf.join("logs"),
        steam_path_buf.clone(),
        desk_log_dir,
        install_root,
    ] {
        let path = dir.join("main.log");
        if path.is_file() {
            // Bounded read; on failure keep looking in the next candidate dir
            // (a locked/huge file must not hide the others).
            if let Ok(lines) = crate::core::logger::tail_file_lines(&path, limit) {
                return lines;
            }
        }
    }
    Vec::new()
}

fn clear_dll_log(app: &tauri::AppHandle) {
    let steam_path = crate::core::settings::require_steam_path(app).unwrap_or_default();
    let steam_path_buf = PathBuf::from(&steam_path);
    let desk_log_dir = crate::core::paths::LocalAppPaths::data_root().join("logs");
    let install_root = crate::core::paths::LocalAppPaths::install_root();

    for dir in [
        steam_path_buf.join("aethercore"),
        steam_path_buf.join("AetherDLL"),
        steam_path_buf.join("logs"),
        steam_path_buf.clone(),
        desk_log_dir,
        install_root,
    ] {
        let path = dir.join("main.log");
        if path.is_file() {
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path);
        }
    }
}

#[cfg(target_os = "windows")]
fn current_time_filename_str() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: SYSTEMTIME is a plain Windows FFI struct, so zero initialization is valid before GetLocalTime fills it.
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: st is valid writable storage with the SYSTEMTIME layout required by GetLocalTime.
    unsafe { GetLocalTime(&mut st) };
    format!("{:02}-{:02}-{:02}", st.wHour, st.wMinute, st.wSecond)
}

#[cfg(not(target_os = "windows"))]
fn current_time_filename_str() -> String {
    "00-00-00".to_string()
}

/// Appends the current HH-MM-SS time to a log file name, matching the time
/// format used in the exported .zip name (e.g. `desk.log.txt` becomes
/// `desk.log_14-32-05.txt`).
fn with_time_suffix(file_name: &str, time: &str) -> String {
    match file_name.rfind('.') {
        Some(idx) if idx > 0 => {
            let (stem, ext) = file_name.split_at(idx);
            format!("{stem}_{time}{ext}")
        }
        _ => format!("{file_name}_{time}"),
    }
}

#[tauri::command]
pub async fn export_logs_bundle(app: tauri::AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || export_logs_bundle_sync(&app))
        .await
        .map_err(|e| format!("Log export task failed: {e}"))?
}

/// Synchronous export (inside `spawn_blocking`): zip creation and file copies
/// must not block the async runtime.
fn export_logs_bundle_sync(app: &tauri::AppHandle) -> Result<String, String> {
    let steam_path = crate::core::settings::require_steam_path(app).unwrap_or_default();
    let downloads_dir = dirs::download_dir()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    export_logs_bundle_for_paths(
        &PathBuf::from(&steam_path),
        &crate::core::paths::LocalAppPaths::data_root(),
        &crate::core::paths::LocalAppPaths::install_root(),
        &downloads_dir,
    )
}

fn export_logs_bundle_for_paths(
    steam_path_buf: &Path,
    data_root: &Path,
    install_root: &Path,
    output_dir: &Path,
) -> Result<String, String> {
    crate::desk_log_info!(
        "logs",
        "Starting export of Desk/DLL/UCO2 session logs plus the last 12 hours of Steam client logs"
    );
    let stage_dir = std::env::temp_dir().join(format!("aether_logs_export_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage_dir);
    std::fs::create_dir_all(&stage_dir)
        .map_err(|e| format!("Failed to create temporary export directory: {e}"))?;

    // The zip mirrors this staging: one folder per artifact family, so a
    // support reader can tell Aether's own logs from Steam's client logs.
    let aether_dir = stage_dir.join("AetherLog");
    let steam_dir = stage_dir.join("SteamLog");
    let manifests_dir = stage_dir.join("AppManifests");
    std::fs::create_dir_all(&aether_dir)
        .map_err(|e| format!("Failed to create temporary export directory: {e}"))?;
    std::fs::create_dir_all(&steam_dir)
        .map_err(|e| format!("Failed to create temporary export directory: {e}"))?;
    std::fs::create_dir_all(&manifests_dir)
        .map_err(|e| format!("Failed to create temporary export directory: {e}"))?;

    let time = current_time_filename_str();
    let timed = |name: &str| with_time_suffix(name, &time);

    let desk_log_dir = data_root.join("logs");
    let config_dir = data_root.join("config");
    let backup_root = data_root.join("backup");
    let has_steam_path = !steam_path_buf.as_os_str().is_empty();

    let mut copied = 0;
    let mut steam_copied = 0;

    // Emit runtime & DLL health diagnostics before copying desk.log so the
    // exported desk.log always carries the current snapshot.
    let vc_report = crate::core::log_diagnostics::probe_vc_redist_x64();
    let dll_report =
        has_steam_path.then(|| crate::core::log_diagnostics::collect_dll_health(steam_path_buf));
    crate::core::log_diagnostics::log_runtime_and_dll_health(
        &vc_report,
        dll_report.as_ref(),
        "export",
    );

    // 1. AetherDesk logs
    for (src, dest_name) in [
        (desk_log_dir.join("desk.log"), "desk.log.txt"),
        (desk_log_dir.join("desk.log.last"), "desk.log.last.txt"),
        (desk_log_dir.join("status.json"), "desk_status.json.txt"),
    ] {
        if src.is_file() && std::fs::copy(&src, aether_dir.join(timed(dest_name))).is_ok() {
            copied += 1;
        }
    }

    // 2. AetherDLL logs across all candidate directories
    let candidate_dirs = [
        steam_path_buf.join("aethercore"),
        steam_path_buf.join("AetherDLL"),
        steam_path_buf.join("logs"),
        steam_path_buf.to_path_buf(),
        desk_log_dir,
        install_root.to_path_buf(),
    ];
    for dir in &candidate_dirs {
        for (file_name, dest_name) in [
            ("main.log", "aetherdll_main.log.txt"),
            ("main.log.last", "aetherdll_main.log.last.txt"),
            ("status.json", "aetherdll_status.json.txt"),
            ("loader_error.log", "aetherdll_loader_error.log.txt"),
        ] {
            let src = dir.join(file_name);
            let dest = aether_dir.join(timed(dest_name));
            if src.is_file() && !dest.exists() && std::fs::copy(&src, &dest).is_ok() {
                copied += 1;
            }
        }
    }

    // 3. UCOnline2 log (%TEMP%\uc_online2.log) — normalized like the viewer
    //    (short timestamp + [UCO2] prefix).
    let uco2_src = uco2_log_path();
    if uco2_src.is_file() {
        if let Ok(content) = std::fs::read_to_string(&uco2_src) {
            let normalized = normalize_uco2_content(&content);
            let dest = aether_dir.join(timed("uc_online2.log.txt"));
            if std::fs::write(&dest, normalized).is_ok() {
                copied += 1;
            }
        }
    }

    // 4. Donor pool learning state. Not a session log, so no time suffix.
    let donors_src = steam_path_buf.join("aethercore").join("donors.txt");
    if donors_src.is_file() && std::fs::copy(&donors_src, aether_dir.join("donors.txt")).is_ok() {
        copied += 1;
    }

    // 4b. Sanitized on-disk diagnostics: Lua summary (no keys/tokens/tickets),
    //     environment & redacted config snapshot, depotcache/backup indexes,
    //     and managed appmanifest_*.acf files across all Steam libraries.
    let mut acf_copied = 0;
    if has_steam_path {
        let lua_bundle = crate::core::log_diagnostics::collect_managed_lua_summary(steam_path_buf);
        if let Ok(json) = serde_json::to_string_pretty(&lua_bundle.report) {
            if std::fs::write(aether_dir.join("lua_summary.json"), json).is_ok() {
                copied += 1;
            }
        }

        let env_snapshot = crate::core::log_diagnostics::build_env_and_config_snapshot(
            steam_path_buf,
            &config_dir,
            env!("CARGO_PKG_VERSION"),
        );
        if let Ok(json) = serde_json::to_string_pretty(&env_snapshot) {
            if std::fs::write(aether_dir.join("env_and_config.json"), json).is_ok() {
                copied += 1;
            }
        }

        if let Some(index) = crate::core::log_diagnostics::build_depotcache_index(steam_path_buf) {
            if std::fs::write(aether_dir.join("depotcache_index.txt"), index).is_ok() {
                copied += 1;
            }
        }

        for (name, bytes) in crate::core::log_diagnostics::collect_managed_acfs(
            steam_path_buf,
            &lua_bundle.referenced_app_ids,
        ) {
            if std::fs::write(manifests_dir.join(name), bytes).is_ok() {
                acf_copied += 1;
            }
        }
    }

    if let Some(backup_index) = crate::core::log_diagnostics::build_backup_index(&backup_root) {
        if std::fs::write(aether_dir.join("backup_index.txt"), backup_index).is_ok() {
            copied += 1;
        }
    }

    // 5. Steam client logs: the same window by stamps (line cutoff) and by
    //    file age (mtime gate), both derived from STEAM_WINDOW_HOURS one way.
    let cutoff_instant = std::time::SystemTime::now()
        - std::time::Duration::from_secs(
            crate::core::steam_logs::STEAM_WINDOW_HOURS.unsigned_abs() * 3600,
        );
    let collected = crate::core::steam_logs::collect_steam_logs(
        steam_path_buf,
        cutoff_instant,
        &crate::core::steam_logs::cutoff_key_12h_before_now(),
    );
    for (name, bytes) in collected {
        if std::fs::write(steam_dir.join(name), &bytes).is_ok() {
            steam_copied += 1;
        }
    }

    let zip_name = format!("AetherLogs_{}.zip", time);
    let zip_path = output_dir.join(&zip_name);
    if zip_path.exists() {
        let _ = std::fs::remove_file(&zip_path);
    }

    let file = std::fs::File::create(&zip_path)
        .map_err(|e| format!("Failed to create ZIP bundle {}: {}", zip_path.display(), e))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    for (zip_prefix, folder) in [
        ("AetherLog", &aether_dir),
        ("SteamLog", &steam_dir),
        ("AppManifests", &manifests_dir),
    ] {
        if let Ok(entries) = std::fs::read_dir(folder) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        let _ = zip.start_file(format!("{zip_prefix}/{name}"), options);
                        if let Ok(content) = std::fs::read(&path) {
                            let _ = std::io::Write::write_all(&mut zip, &content);
                        }
                    }
                }
            }
        }
    }
    let _ = zip.finish();
    let _ = std::fs::remove_dir_all(&stage_dir);

    let total_exported = copied + steam_copied + acf_copied;
    crate::desk_log_info!(
        "logs",
        "Successfully exported {} file(s) ({} Aether/diagnostics, {} Steam logs, {} appmanifests) into {}",
        total_exported,
        copied,
        steam_copied,
        acf_copied,
        zip_path.display()
    );
    Ok(format!(
        "Exported {} log file(s) to {}",
        total_exported,
        zip_path.display()
    ))
}

/// Downloads a single log document (the view's selected source) into the
/// Downloads folder, with the same timestamped name as the zip
/// (e.g. `desk.log_14-32-05.txt`). For "both"/"all" it creates the single
/// `all.log_<time>.txt` document with the tagged lines, same procedure as
/// the others.
#[tauri::command]
pub async fn export_log_source(
    app: tauri::AppHandle,
    source: Option<String>,
) -> Result<String, String> {
    let mode = source.unwrap_or_else(|| "desk".to_string()).to_lowercase();
    tauri::async_runtime::spawn_blocking(move || export_log_source_sync(&app, &mode))
        .await
        .map_err(|e| format!("Log export task failed: {e}"))?
}

fn export_log_source_sync(app: &tauri::AppHandle, mode: &str) -> Result<String, String> {
    let time = current_time_filename_str();
    let (base_name, content) = match mode {
        "dll" => (
            "aetherdll_main.log.txt",
            read_dll_tail_lines(app, usize::MAX).join("\n"),
        ),
        "uco2" => (
            "uc_online2.log.txt",
            read_uco2_tail_lines(usize::MAX).join("\n"),
        ),
        "both" => {
            let desk = crate::core::logger::read_tail_lines(usize::MAX)?;
            let dll = read_dll_tail_lines(app, usize::MAX);
            let uco2 = read_uco2_tail_lines(usize::MAX);
            (
                "all.log.txt",
                merge_tagged(desk, dll, uco2, usize::MAX).join("\n"),
            )
        }
        _ => (
            "desk.log.txt",
            crate::core::logger::read_tail_lines(usize::MAX)?.join("\n"),
        ),
    };

    let file_name = with_time_suffix(base_name, &time);
    let downloads_dir = dirs::download_dir()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let dest = downloads_dir.join(&file_name);
    if dest.exists() {
        let _ = std::fs::remove_file(&dest);
    }
    std::fs::write(&dest, content)
        .map_err(|e| format!("Failed to write {}: {}", dest.display(), e))?;

    crate::desk_log_info!(
        "logs",
        "Exported log source '{}' to {}",
        mode,
        dest.display()
    );
    Ok(format!("Exported {} to {}", file_name, dest.display()))
}

const MAX_FRONTEND_MODULE_CHARS: usize = 24;
const MAX_FRONTEND_MESSAGE_CHARS: usize = 1024;

/// Sanitizes a frontend log field to enforce the single-line, no-control-char
/// log contract (`docs/shared_contracts.md` §10) and cap IPC payload length.
fn sanitize_frontend_log_field(raw: &str, max_chars: usize, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch == '\r' || ch == '\n' || ch == '\t' || ch.is_control() {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    trimmed.chars().take(max_chars).collect()
}

fn parse_frontend_log_level(raw: &str) -> crate::core::logger::LogLevel {
    match raw.trim().to_ascii_lowercase().as_str() {
        "trace" => crate::core::logger::LogLevel::Trace,
        "debug" => crate::core::logger::LogLevel::Debug,
        "warn" | "warning" => crate::core::logger::LogLevel::Warn,
        "error" => crate::core::logger::LogLevel::Error,
        _ => crate::core::logger::LogLevel::Info,
    }
}

/// Appends a structured frontend event (such as `sm=*` state-machine
/// transitions) to `desk.log` so runtime diagnostics and exported AetherLogs
/// bundles capture both backend and UI timelines together.
#[tauri::command]
pub fn log_frontend_event(level: String, module: String, message: String) {
    let parsed_level = parse_frontend_log_level(&level);
    let safe_module = sanitize_frontend_log_field(&module, MAX_FRONTEND_MODULE_CHARS, "ui");
    let safe_message = sanitize_frontend_log_field(&message, MAX_FRONTEND_MESSAGE_CHARS, "(empty)");
    crate::core::logger::write(parsed_level, &safe_module, &safe_message);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_limit_is_bounded_for_ipc_callers() {
        assert_eq!(clamp_tail_lines(None), DEFAULT_TAIL_LINES);
        assert_eq!(clamp_tail_lines(Some(500)), 500);
        assert_eq!(clamp_tail_lines(Some(0)), 1);
        assert_eq!(clamp_tail_lines(Some(usize::MAX)), MAX_TAIL_LINES);
        assert_eq!(clamp_tail_lines(Some(1_000_000)), MAX_TAIL_LINES);
    }

    #[test]
    fn uco2_normalize_keeps_the_date_and_shortens_the_tag() {
        let out = normalize_uco2_content("[2026-08-17 12:45:40.924] [UCOnline2] hello");
        assert_eq!(out, "[2026-08-17 12:45:40.924] [UCO2] hello");
    }

    #[test]
    fn merged_logs_sort_across_days_and_sources() {
        let desk = vec![
            "[2026-08-18 00:00:01.000] [PID:00001] [TID:00001] [INFO ] [Desk] second day"
                .to_string(),
        ];
        let dll = vec![];
        let uco2 = vec!["[2026-08-17 23:59:59.999] [UCO2] first day".to_string()];
        let merged = merge_tagged(desk, dll, uco2, 100);
        assert_eq!(merged.len(), 2);
        assert!(
            merged[0].contains("first day"),
            "unexpected order: {merged:?}"
        );
        assert!(
            merged[1].contains("second day"),
            "unexpected order: {merged:?}"
        );
    }

    #[test]
    fn export_bundle_includes_sanitized_diagnostics_cloud_log_and_managed_acfs() {
        use std::io::Read;
        let tmp = tempfile::TempDir::new().unwrap();
        let steam = tmp.path().join("Steam");
        let data_root = tmp.path().join("AetherData");
        let out_dir = tmp.path().join("out");

        std::fs::create_dir_all(steam.join("config").join("stplug-in")).unwrap();
        std::fs::create_dir_all(steam.join("steamapps")).unwrap();
        std::fs::create_dir_all(steam.join("depotcache")).unwrap();
        std::fs::create_dir_all(steam.join("logs")).unwrap();
        std::fs::create_dir_all(steam.join("aethercore")).unwrap();
        std::fs::create_dir_all(data_root.join("config")).unwrap();
        std::fs::create_dir_all(data_root.join("logs")).unwrap();
        std::fs::create_dir_all(data_root.join("backup").join("220")).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        std::fs::write(
            steam.join("config").join("stplug-in").join("220.lua"),
            "addappid(220)\naddappid(340, 1, \"secret_hex_key_abc\")\nsetManifestid(221, \"123456\")\n",
        )
        .unwrap();
        std::fs::write(
            steam.join("steamapps").join("appmanifest_220.acf"),
            "\"AppState\" { \"appid\" \"220\" }",
        )
        .unwrap();
        std::fs::write(
            steam.join("steamapps").join("appmanifest_340.acf"),
            "\"AppState\" { \"appid\" \"340\" }",
        )
        .unwrap();
        std::fs::write(
            steam.join("steamapps").join("appmanifest_999.acf"),
            "\"AppState\" { \"appid\" \"999\" }",
        )
        .unwrap();
        std::fs::write(steam.join("depotcache").join("221_123456.manifest"), b"bin").unwrap();
        std::fs::write(
            steam.join("logs").join("cloud_log.txt"),
            "[2099-01-01 00:00:00] Cloud sync test\n",
        )
        .unwrap();
        std::fs::write(
            steam.join("aethercore").join("loader_error.log"),
            "[2099-01-01 00:00:00] win32_error=126\n",
        )
        .unwrap();
        std::fs::write(
            data_root.join("config").join("settings.json"),
            r#"{"hubcapApiKey":"hc_live_secret","theme":"dark"}"#,
        )
        .unwrap();
        std::fs::write(
            data_root.join("config").join("aethercore.toml"),
            "[logging]\nlevel = \"debug\"\n[hubcap]\napi_key = \"toml_secret\"\n",
        )
        .unwrap();
        std::fs::write(
            data_root.join("backup").join("220").join("ach.bin"),
            b"1234",
        )
        .unwrap();

        let msg = export_logs_bundle_for_paths(&steam, &data_root, tmp.path(), &out_dir).unwrap();
        assert!(msg.contains("Exported"));

        let zip_path = std::fs::read_dir(&out_dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().and_then(|e| e.to_str()) == Some("zip"))
            .expect("zip file created");

        let file = std::fs::File::open(&zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut names = Vec::new();
        for i in 0..archive.len() {
            names.push(archive.by_index(i).unwrap().name().unwrap().into_owned());
        }

        assert!(names.iter().any(|n| n == "AetherLog/lua_summary.json"));
        assert!(names.iter().any(|n| n == "AetherLog/env_and_config.json"));
        assert!(names
            .iter()
            .any(|n| n.starts_with("AetherLog/aetherdll_loader_error.log")));
        assert!(names.iter().any(|n| n == "AetherLog/depotcache_index.txt"));
        assert!(names.iter().any(|n| n == "AetherLog/backup_index.txt"));
        assert!(names.iter().any(|n| n == "SteamLog/cloud_log.txt"));
        assert!(names
            .iter()
            .any(|n| n == "AppManifests/appmanifest_220.acf"));
        assert!(names
            .iter()
            .any(|n| n == "AppManifests/appmanifest_340.acf"));
        assert!(!names
            .iter()
            .any(|n| n == "AppManifests/appmanifest_999.acf"));

        let mut lua_json = String::new();
        archive
            .by_name("AetherLog/lua_summary.json")
            .unwrap()
            .read_to_string(&mut lua_json)
            .unwrap();
        assert!(!lua_json.contains("secret_hex_key_abc"));

        let mut env_json = String::new();
        archive
            .by_name("AetherLog/env_and_config.json")
            .unwrap()
            .read_to_string(&mut env_json)
            .unwrap();
        assert!(!env_json.contains("hc_live_secret"));
        assert!(!env_json.contains("toml_secret"));
        assert!(env_json.contains("[REDACTED]"));
        assert!(env_json.contains("\"vcRedist\""));
        assert!(env_json.contains("\"dllHealth\""));
    }

    #[test]
    fn frontend_log_sanitizes_single_line_and_bounds_length() {
        assert_eq!(
            sanitize_frontend_log_field("sm=cloud_saves\nevent=OP_START\r\tfrom=idle", 64, "empty"),
            "sm=cloud_saves event=OP_START  from=idle"
        );
        assert_eq!(sanitize_frontend_log_field("   \n\r ", 24, "ui"), "ui");
        assert_eq!(sanitize_frontend_log_field("abcdef", 4, "ui"), "abcd");
        assert_eq!(
            parse_frontend_log_level("DEBUG"),
            crate::core::logger::LogLevel::Debug
        );
        assert_eq!(
            parse_frontend_log_level("warn"),
            crate::core::logger::LogLevel::Warn
        );
        assert_eq!(
            parse_frontend_log_level("error"),
            crate::core::logger::LogLevel::Error
        );
        assert_eq!(
            parse_frontend_log_level("unknown"),
            crate::core::logger::LogLevel::Info
        );
    }
}
