//! Isolated `rclone` CLI adapter, provider configuration, and JSON log parser.
//!
//! Every command passes `--config <AetherData>/cloud/rclone/rclone.conf` so
//! AetherDesk never touches `%APPDATA%\rclone`. Tokens and credentials are
//! scrubbed from stderr/logs before surfacing to the logger or UI.

use crate::cloud::runner::{is_sync_cancelled, ProcessOutput, ProcessRunner};
use crate::cloud::types::{CloudError, CloudTransferProgress};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// Safety timeout for interactive OAuth flows (`rclone config create`).
pub const OAUTH_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Maximum number of state-machine iterations allowed during OAuth setup.
const MAX_OAUTH_STEPS: usize = 12;

/// Built-in Aether Google Drive Desktop OAuth credentials.
///
/// Injected at compile time via `AETHER_GDRIVE_CLIENT_ID` and
/// `AETHER_GDRIVE_CLIENT_SECRET`, and overridable at runtime via
/// `CloudProviderConfig::Drive`.
fn builtin_drive_oauth_credentials() -> (Option<&'static str>, Option<&'static str>) {
    let id = option_env!("AETHER_GDRIVE_CLIENT_ID").unwrap_or("").trim();
    let secret = option_env!("AETHER_GDRIVE_CLIENT_SECRET")
        .unwrap_or("")
        .trim();
    if id.is_empty() || secret.is_empty() {
        (None, None)
    } else {
        (Some(id), Some(secret))
    }
}

fn resolve_drive_oauth_credentials(
    client_id: Option<&str>,
    client_secret: Option<&str>,
) -> (Option<String>, Option<String>) {
    let user_id = client_id.map(str::trim).filter(|s| !s.is_empty());
    let user_secret = client_secret.map(str::trim).filter(|s| !s.is_empty());
    if user_id.is_some() || user_secret.is_some() {
        return (user_id.map(str::to_string), user_secret.map(str::to_string));
    }
    let (def_id, def_secret) = builtin_drive_oauth_credentials();
    (def_id.map(str::to_string), def_secret.map(str::to_string))
}

/// Global handle for cancelling an in-flight interactive OAuth child process.
static ACTIVE_OAUTH_CHILD: LazyLock<Mutex<Option<ActiveOAuthProcess>>> =
    LazyLock::new(|| Mutex::new(None));
static OAUTH_CANCELLED: AtomicBool = AtomicBool::new(false);

struct ActiveOAuthProcess {
    child_pid: u32,
}

/// Requests cancellation of any in-flight OAuth authorization process.
pub fn cancel_active_oauth() -> bool {
    OAUTH_CANCELLED.store(true, Ordering::SeqCst);
    let pid = ACTIVE_OAUTH_CHILD
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|p| p.child_pid));
    if let Some(pid) = pid {
        crate::desk_log_info!(
            "cloud",
            "Cancelling active rclone OAuth process (pid={pid})"
        );
        terminate_pid(pid);
        return true;
    }
    false
}

#[cfg(windows)]
fn terminate_pid(pid: u32) {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/PID", &pid.to_string(), "/T", "/F"]);
    cmd.creation_flags(crate::cloud::runner::CREATE_NO_WINDOW);
    let _ = cmd.output();
}

#[cfg(not(windows))]
fn terminate_pid(pid: u32) {
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
}

/// Provider configuration submitted from the Backup view or tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "camelCase")]
pub enum CloudProviderConfig {
    #[serde(rename_all = "camelCase")]
    Drive {
        #[serde(default, alias = "client_id")]
        client_id: Option<String>,
        #[serde(default, alias = "client_secret")]
        client_secret: Option<String>,
    },
    OneDrive,
    Dropbox,
    S3 {
        endpoint: String,
        region: Option<String>,
        access_key_id: String,
        secret_access_key: String,
    },
    Webdav {
        url: String,
        vendor: Option<String>,
        user: String,
        pass: String,
    },
    Local {
        path: String,
    },
}

impl CloudProviderConfig {
    pub fn provider_id(&self) -> &'static str {
        match self {
            Self::Drive { .. } => "drive",
            Self::OneDrive => "onedrive",
            Self::Dropbox => "dropbox",
            Self::S3 { .. } => "s3",
            Self::Webdav { .. } => "webdav",
            Self::Local { .. } => "local",
        }
    }

    pub fn is_interactive_oauth(&self) -> bool {
        matches!(self, Self::Drive { .. } | Self::OneDrive | Self::Dropbox)
    }
}

/// Entry returned by `rclone lsjson`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RcloneListEntry {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub is_dir: bool,
    #[serde(default)]
    pub mod_time: Option<String>,
}

/// Scrubs credentials, OAuth tokens, and signed URL secrets from rclone output.
pub fn sanitize_rclone_output(input: &str) -> String {
    static SECRET_KV_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)("(?:access_token|refresh_token|id_token|client_secret|secret_access_key|pass|password|token)"\s*:\s*)"[^"]*""#,
        )
        .expect("valid regex")
    });
    static QUERY_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)((?:X-Amz-Signature|X-Amz-Credential|X-Amz-Security-Token|sig|token|access_token|refresh_token|client_secret|secret_access_key|pass|password)=)(?:"[^"]*"|'[^']*'|[^\s&"']+)"#,
        )
        .expect("valid regex")
    });
    static BEARER_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-~+/]+=*").expect("valid regex"));

    let step1 = SECRET_KV_RE.replace_all(input, r#"$1"[REDACTED]""#);
    let step2 = QUERY_SECRET_RE.replace_all(&step1, "$1[REDACTED]");
    BEARER_RE.replace_all(&step2, "$1[REDACTED]").into_owned()
}

/// Returns true when rclone's output indicates expired or revoked OAuth credentials.
pub fn is_rclone_not_found(status_code: Option<i32>, combined_output: &str) -> bool {
    // rclone exit codes 3 (directory not found) and 4 (file not found) are
    // documented stable contracts across backends.
    if matches!(status_code, Some(3) | Some(4)) {
        return true;
    }
    let lower = combined_output.to_ascii_lowercase();
    [
        "object not found",
        "directory not found",
        "file not found",
        "doesn't exist",
        "no such file",
        "not_found",
        "nosuchkey",
        "itemnotfound",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_auth_expired_message(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("invalid_grant")
        || lower.contains("token expired")
        || lower.contains("couldn't fetch token")
        || lower.contains("failed to refresh token")
        || lower.contains("401 unauthorized")
        || lower.contains("token has been expired or revoked")
        || lower.contains("oauth2: cannot fetch token")
}

#[derive(Debug, Deserialize)]
struct RcloneLogLine {
    #[serde(default)]
    level: String,
    #[serde(default)]
    msg: String,
    #[serde(default)]
    stats: Option<RcloneStats>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RcloneStats {
    #[serde(default)]
    bytes: u64,
    #[serde(default)]
    total_bytes: u64,
    #[serde(default)]
    speed: f64,
    #[serde(default)]
    eta: Option<f64>,
    #[serde(default)]
    transferring: Vec<RcloneTransferringItem>,
}

#[derive(Debug, Deserialize)]
struct RcloneTransferringItem {
    #[serde(default)]
    name: String,
}

/// Outcome of parsing a single line of `rclone --use-json-log` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RcloneLogEvent {
    Progress(CloudTransferProgress),
    AuthExpired(String),
    Error(String),
    Ignored,
}

/// Parses one JSON log line produced by `rclone --use-json-log --stats=500ms`.
///
/// Malformed or non-JSON lines return `RcloneLogEvent::Ignored` without panicking.
pub fn parse_json_log_line(line: &str, app_id: Option<u32>) -> RcloneLogEvent {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return RcloneLogEvent::Ignored;
    }
    let Ok(parsed) = serde_json::from_str::<RcloneLogLine>(trimmed) else {
        return RcloneLogEvent::Ignored;
    };

    if let Some(stats) = parsed.stats {
        let speed_bps = if stats.speed.is_finite() && stats.speed >= 0.0 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                stats.speed as u64
            }
        } else {
            0
        };
        let eta_secs = stats.eta.and_then(|v| {
            if v.is_finite() && v >= 0.0 {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                Some(v as u64)
            } else {
                None
            }
        });
        let current_file = stats
            .transferring
            .into_iter()
            .find(|item| !item.name.is_empty())
            .map(|item| item.name);

        return RcloneLogEvent::Progress(CloudTransferProgress {
            app_id,
            transferred_bytes: stats.bytes,
            total_bytes: stats.total_bytes,
            speed_bps,
            eta_secs,
            current_file,
        });
    }

    if is_auth_expired_message(&parsed.msg) {
        return RcloneLogEvent::AuthExpired(sanitize_rclone_output(&parsed.msg));
    }

    if parsed.level.eq_ignore_ascii_case("error") {
        return RcloneLogEvent::Error(sanitize_rclone_output(&parsed.msg));
    }

    RcloneLogEvent::Ignored
}

/// Builds the full `remote:path` specification cleanly without duplicate slashes.
pub fn remote_spec(remote_name: &str, remote_path: &str) -> String {
    let name = remote_name.trim().trim_end_matches(':');
    let path = remote_path.trim().replace('\\', "/");
    let clean = path.trim_matches('/');
    if clean.is_empty() {
        format!("{name}:")
    } else {
        format!("{name}:{clean}")
    }
}

/// Builds CLI arguments for configuring a non-interactive provider via
/// `rclone config create --non-interactive`.
pub fn build_non_interactive_config_args(
    remote_name: &str,
    cfg: &CloudProviderConfig,
) -> Result<Vec<String>, CloudError> {
    let mut args = vec![
        "config".to_string(),
        "create".to_string(),
        remote_name.to_string(),
    ];

    match cfg {
        CloudProviderConfig::S3 {
            endpoint,
            region,
            access_key_id,
            secret_access_key,
            ..
        } => {
            if endpoint.trim().is_empty()
                || access_key_id.trim().is_empty()
                || secret_access_key.trim().is_empty()
            {
                return Err(CloudError::InvalidData(
                    "S3 endpoint, access key, and secret key are required.".to_string(),
                ));
            }
            args.push("s3".to_string());
            args.push("provider=Other".to_string());
            args.push("env_auth=false".to_string());
            args.push(format!("endpoint={}", endpoint.trim()));
            if let Some(reg) = region.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push(format!("region={reg}"));
            }
            args.push("--non-interactive".to_string());
            let _ = (access_key_id, secret_access_key);
        }
        CloudProviderConfig::Webdav {
            url,
            vendor,
            user,
            pass,
        } => {
            if url.trim().is_empty() {
                return Err(CloudError::InvalidData(
                    "WebDAV URL is required.".to_string(),
                ));
            }
            args.push("webdav".to_string());
            args.push(format!("url={}", url.trim()));
            args.push(format!(
                "vendor={}",
                vendor
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("other")
            ));
            if !user.trim().is_empty() {
                args.push(format!("user={}", user.trim()));
            }
            let _ = pass;
            args.push("--non-interactive".to_string());
        }
        CloudProviderConfig::Local { path } => {
            if path.trim().is_empty() {
                return Err(CloudError::InvalidData(
                    "Local sync folder path is required.".to_string(),
                ));
            }
            args.push("alias".to_string());
            args.push(format!("remote={}", path.trim()));
            args.push("--non-interactive".to_string());
        }
        CloudProviderConfig::Drive { .. }
        | CloudProviderConfig::OneDrive
        | CloudProviderConfig::Dropbox => {
            return Err(CloudError::InvalidData(
                "OAuth providers require interactive authorization.".to_string(),
            ));
        }
    }

    Ok(args)
}

/// Inserts or replaces `[remote_name]` in an `rclone.conf` INI file atomically,
/// preserving all unrelated remote sections.
fn upsert_rclone_ini_section(
    config_path: &Path,
    remote_name: &str,
    entries: &[(&str, String)],
) -> Result<(), CloudError> {
    let remote = remote_name.trim();
    if remote.is_empty() || remote.contains(['[', ']', '\r', '\n']) {
        return Err(CloudError::InvalidData(
            "Invalid rclone remote name.".to_string(),
        ));
    }
    for (key, value) in entries {
        if key.contains(['\r', '\n', '=']) || value.contains(['\r', '\n']) {
            return Err(CloudError::InvalidData(
                "rclone configuration values must not contain line breaks.".to_string(),
            ));
        }
    }

    let existing = match fs::read_to_string(config_path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => {
            return Err(CloudError::Io(format!(
                "read {}: {err}",
                config_path.display()
            )));
        }
    };

    let target_header = format!("[{remote}]");
    let mut kept_lines: Vec<&str> = Vec::new();
    let mut skipping = false;
    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            skipping = trimmed == target_header;
        }
        if !skipping {
            kept_lines.push(line);
        }
    }
    while kept_lines.last().is_some_and(|line| line.trim().is_empty()) {
        kept_lines.pop();
    }

    let mut out = String::new();
    for line in kept_lines {
        out.push_str(line);
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&target_header);
    out.push('\n');
    for (key, value) in entries {
        out.push_str(key);
        out.push_str(" = ");
        out.push_str(value);
        out.push('\n');
    }

    crate::core::state_io::write_atomic(config_path, out.as_bytes()).map_err(CloudError::Io)
}

#[derive(Debug, Deserialize)]
struct RcloneConfigStepResponse {
    #[serde(rename = "State", default)]
    state: String,
    #[serde(rename = "Option", default)]
    option: Option<RcloneConfigOption>,
    #[serde(rename = "Error", default)]
    error: String,
}

#[derive(Debug, Deserialize)]
struct RcloneConfigOption {
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "Default", default)]
    default: Option<serde_json::Value>,
    #[serde(rename = "DefaultStr", default)]
    default_str: Option<String>,
    #[serde(rename = "Examples", default)]
    examples: Vec<RcloneConfigExample>,
}

#[derive(Debug, Deserialize)]
struct RcloneConfigExample {
    #[serde(rename = "Value", default)]
    value: String,
    #[serde(rename = "Help", default)]
    help: String,
}

fn is_personal_onedrive_candidate(value: &str, help: &str) -> bool {
    let help_lower = help.to_ascii_lowercase();
    help_lower.contains("personal") || !value.starts_with("b!")
}

fn ordered_onedrive_drive_candidates(opt: &RcloneConfigOption) -> Vec<String> {
    let mut personal = Vec::new();
    let mut other = Vec::new();
    let mut push_unique = |val: String, is_personal: bool| {
        if val.is_empty() || personal.contains(&val) || other.contains(&val) {
            return;
        }
        if is_personal {
            personal.push(val);
        } else {
            other.push(val);
        }
    };

    for example in &opt.examples {
        let trimmed = example.value.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_pers = is_personal_onedrive_candidate(trimmed, &example.help);
        push_unique(trimmed.to_string(), is_pers);
    }

    if let Some(def) = option_default_string(opt) {
        let is_pers = is_personal_onedrive_candidate(&def, "");
        push_unique(def, is_pers);
    }

    personal.extend(other);
    personal
}

fn format_oauth_error_detail(provider_id: &str, clean_err: String) -> String {
    if provider_id == "onedrive"
        && (clean_err.contains("ObjectHandle is Invalid")
            || clean_err.contains("Failed to query root for drive"))
    {
        return format!(
            "{clean_err} — The signed-in Microsoft account's OneDrive drive is unavailable or not provisioned (for example, an inactive work/school account). Sign out of that account in your browser or open onedrive.live.com once, then try Connect again."
        );
    }
    if provider_id == "drive" {
        let lower = clean_err.to_ascii_lowercase();
        if lower.contains("rate_limit_exceeded")
            || (lower.contains("403") && lower.contains("rate"))
        {
            return format!(
                "{clean_err} — Google Drive OAuth rate limit exceeded. Wait a moment and retry, or supply your own Google Cloud Desktop OAuth Client ID and Secret under Advanced OAuth settings."
            );
        }
    }
    clean_err
}

fn option_default_string(opt: &RcloneConfigOption) -> Option<String> {
    if let Some(value) = &opt.default {
        match value {
            serde_json::Value::String(s) if !s.trim().is_empty() => return Some(s.clone()),
            serde_json::Value::Bool(b) => return Some(b.to_string()),
            serde_json::Value::Number(n) => return Some(n.to_string()),
            _ => {}
        }
    }
    opt.default_str
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn choose_oauth_step_answer(
    provider_id: &str,
    option: Option<&RcloneConfigOption>,
) -> Result<String, CloudError> {
    let Some(opt) = option else {
        return Ok(String::new());
    };
    match opt.name.as_str() {
        "config_is_local" => Ok("true".to_string()),
        "config_type" if provider_id == "onedrive" => Ok("onedrive".to_string()),
        "config_driveid" if provider_id == "onedrive" => {
            let candidates = ordered_onedrive_drive_candidates(opt);
            if let Some(first) = candidates.into_iter().next() {
                Ok(first)
            } else {
                Err(CloudError::ProcessFailed {
                    tool: "rclone".to_string(),
                    detail: "OneDrive did not return a selectable drive ID.".to_string(),
                })
            }
        }
        "config_drive_ok" if provider_id == "onedrive" => Ok("true".to_string()),
        "config_team_drive" | "team_drive" if provider_id == "drive" => Ok("false".to_string()),
        _ => Ok(option_default_string(opt).unwrap_or_default()),
    }
}

fn build_oauth_create_args(remote_name: &str, cfg: &CloudProviderConfig) -> Vec<String> {
    let mut args = vec![
        "config".to_string(),
        "create".to_string(),
        remote_name.to_string(),
        cfg.provider_id().to_string(),
    ];
    if let CloudProviderConfig::Drive {
        client_id,
        client_secret,
    } = cfg
    {
        // Restrict Google Drive access to files and folders created by Aether.
        args.push("scope=drive.file".to_string());
        let (resolved_id, resolved_secret) =
            resolve_drive_oauth_credentials(client_id.as_deref(), client_secret.as_deref());
        if let Some(id) = resolved_id {
            args.push(format!("client_id={id}"));
        }
        if let Some(secret) = resolved_secret {
            args.push(format!("client_secret={secret}"));
        }
    }
    args.push("--non-interactive".to_string());
    args
}

fn build_oauth_continue_args(remote_name: &str, state: &str, answer: &str) -> Vec<String> {
    vec![
        "config".to_string(),
        "update".to_string(),
        remote_name.to_string(),
        "--non-interactive".to_string(),
        "--continue".to_string(),
        "--state".to_string(),
        state.to_string(),
        "--result".to_string(),
        answer.to_string(),
    ]
}

/// Adapter around `rclone.exe` using an isolated config file.
pub struct RcloneAdapter<R: ProcessRunner> {
    exe_path: PathBuf,
    config_path: PathBuf,
    runner: R,
    provider: Option<String>,
}

impl<R: ProcessRunner> RcloneAdapter<R> {
    pub fn new(exe_path: PathBuf, config_path: PathBuf, runner: R) -> Self {
        Self {
            exe_path,
            config_path,
            runner,
            provider: None,
        }
    }

    /// Associates a cloud provider ID (e.g. `"drive"`) so provider-specific
    /// transfer optimizations such as `--drive-chunk-size=32M` can be applied.
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        let trimmed = provider.into().trim().to_ascii_lowercase();
        self.provider = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    fn append_provider_transfer_flags(&self, args: &mut Vec<String>) {
        if self.provider.as_deref() == Some("drive") {
            args.push("--drive-chunk-size=32M".to_string());
        }
    }

    fn ensure_config_parent(&self) -> Result<(), CloudError> {
        if let Some(parent) = self.config_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| CloudError::Io(format!("create {}: {e}", parent.display())))?;
        }
        Ok(())
    }

    fn base_args(&self) -> Vec<String> {
        vec![
            "--config".to_string(),
            self.config_path.to_string_lossy().into_owned(),
        ]
    }

    fn run_checked(&self, sub_args: &[String]) -> Result<String, CloudError> {
        self.ensure_config_parent()?;
        let mut args = self.base_args();
        args.extend(sub_args.iter().cloned());

        let output = self
            .runner
            .run(&self.exe_path, &args, None)
            .map_err(|detail| CloudError::ProcessFailed {
                tool: "rclone".to_string(),
                detail: sanitize_rclone_output(&detail),
            })?;

        if !output.success() {
            let combined = format!("{}\n{}", output.stderr, output.stdout);
            if is_auth_expired_message(&combined) {
                return Err(CloudError::AuthExpired(sanitize_rclone_output(
                    output.stderr.trim(),
                )));
            }
            let detail = if output.stderr.trim().is_empty() {
                format!("rclone exited with status {:?}", output.status_code)
            } else {
                sanitize_rclone_output(output.stderr.trim())
            };
            return Err(CloudError::ProcessFailed {
                tool: "rclone".to_string(),
                detail,
            });
        }

        Ok(output.stdout)
    }

    /// Atomically updates or appends `[remote_name]` in `rclone.conf` without
    /// passing S3/WebDAV secrets on the child process command line.
    fn obscure_secret(&self, secret: &str) -> Result<String, CloudError> {
        let args = vec!["obscure".to_string(), "-".to_string()];
        let output = self
            .runner
            .run_with_stdin(&self.exe_path, &args, None, secret.as_bytes())
            .map_err(|detail| CloudError::ProcessFailed {
                tool: "rclone".to_string(),
                detail: sanitize_rclone_output(&detail),
            })?;
        if !output.success() {
            return Err(CloudError::ProcessFailed {
                tool: "rclone".to_string(),
                detail: sanitize_rclone_output(output.stderr.trim()),
            });
        }
        let obscured = output.stdout.trim().to_string();
        if obscured.is_empty() {
            return Err(CloudError::ProcessFailed {
                tool: "rclone".to_string(),
                detail: "rclone obscure returned empty output".to_string(),
            });
        }
        Ok(obscured)
    }

    /// Configures a non-interactive provider (S3/R2, WebDAV, Local) in `rclone.conf`
    /// without exposing credentials on process `argv`.
    pub fn configure_non_interactive(
        &self,
        remote_name: &str,
        cfg: &CloudProviderConfig,
    ) -> Result<(), CloudError> {
        crate::desk_log_info!(
            "cloud",
            "Configuring non-interactive provider '{}' (remote '{}')",
            cfg.provider_id(),
            remote_name
        );
        self.ensure_config_parent()?;
        let entries = match cfg {
            CloudProviderConfig::S3 {
                endpoint,
                region,
                access_key_id,
                secret_access_key,
                ..
            } => {
                if endpoint.trim().is_empty()
                    || access_key_id.trim().is_empty()
                    || secret_access_key.trim().is_empty()
                {
                    return Err(CloudError::InvalidData(
                        "S3 endpoint, access key, and secret key are required.".to_string(),
                    ));
                }
                let mut rows = vec![
                    ("type", "s3".to_string()),
                    ("provider", "Other".to_string()),
                    ("env_auth", "false".to_string()),
                    ("access_key_id", access_key_id.trim().to_string()),
                    ("secret_access_key", secret_access_key.trim().to_string()),
                    ("endpoint", endpoint.trim().to_string()),
                ];
                if let Some(reg) = region.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    rows.push(("region", reg.to_string()));
                }
                rows
            }
            CloudProviderConfig::Webdav {
                url,
                vendor,
                user,
                pass,
            } => {
                if url.trim().is_empty() {
                    return Err(CloudError::InvalidData(
                        "WebDAV URL is required.".to_string(),
                    ));
                }
                let mut rows = vec![
                    ("type", "webdav".to_string()),
                    ("url", url.trim().to_string()),
                    (
                        "vendor",
                        vendor
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("other")
                            .to_string(),
                    ),
                ];
                if !user.trim().is_empty() {
                    rows.push(("user", user.trim().to_string()));
                }
                if !pass.is_empty() {
                    rows.push(("pass", self.obscure_secret(pass)?));
                }
                rows
            }
            CloudProviderConfig::Local { path } => {
                if path.trim().is_empty() {
                    return Err(CloudError::InvalidData(
                        "Local sync folder path is required.".to_string(),
                    ));
                }
                vec![
                    ("type", "alias".to_string()),
                    ("remote", path.trim().to_string()),
                ]
            }
            CloudProviderConfig::Drive { .. }
            | CloudProviderConfig::OneDrive
            | CloudProviderConfig::Dropbox => {
                return Err(CloudError::InvalidData(
                    "OAuth providers require interactive authorization.".to_string(),
                ));
            }
        };
        upsert_rclone_ini_section(&self.config_path, remote_name, &entries)
    }

    /// Runs rclone's non-interactive JSON state machine for OAuth providers
    /// (`drive`, `onedrive`, `dropbox`) with cancellation and timeout support,
    /// removing partial remotes on failure.
    pub fn configure_interactive_oauth(
        &self,
        remote_name: &str,
        cfg: &CloudProviderConfig,
    ) -> Result<(), CloudError> {
        if !cfg.is_interactive_oauth() {
            return self.configure_non_interactive(remote_name, cfg);
        }
        self.ensure_config_parent()?;
        OAUTH_CANCELLED.store(false, Ordering::SeqCst);
        let deadline = Instant::now() + OAUTH_TIMEOUT;
        self.configure_oauth_with_step_runner(remote_name, cfg, |step_args| {
            self.run_cancellable_oauth_step(step_args, deadline)
        })
    }

    fn configure_oauth_with_step_runner<F>(
        &self,
        remote_name: &str,
        cfg: &CloudProviderConfig,
        mut run_step: F,
    ) -> Result<(), CloudError>
    where
        F: FnMut(&[String]) -> Result<ProcessOutput, CloudError>,
    {
        self.ensure_config_parent()?;
        let provider_id = cfg.provider_id();
        crate::desk_log_info!(
            "cloud",
            "Starting OAuth state machine for provider '{provider_id}' (remote '{remote_name}')"
        );

        let mut step_args = build_oauth_create_args(remote_name, cfg);
        let mut pending_drive_retry: Option<(String, Vec<String>)> = None;
        let flow_result = (|| -> Result<(), CloudError> {
            for step_idx in 0..MAX_OAUTH_STEPS {
                let output = run_step(&step_args)?;
                if !output.success() {
                    let combined = format!("{}\n{}", output.stderr, output.stdout);
                    if is_auth_expired_message(&combined) {
                        let detail = sanitize_rclone_output(output.stderr.trim());
                        crate::desk_log_warn!(
                            "cloud",
                            "OAuth auth error for '{provider_id}' at step {}: {detail}",
                            step_idx + 1
                        );
                        return Err(CloudError::AuthExpired(detail));
                    }
                    let raw_detail = if !output.stderr.trim().is_empty() {
                        sanitize_rclone_output(output.stderr.trim())
                    } else if !output.stdout.trim().is_empty() {
                        sanitize_rclone_output(output.stdout.trim())
                    } else {
                        format!(
                            "OAuth authorization exited with status {:?}",
                            output.status_code
                        )
                    };
                    let detail = format_oauth_error_detail(provider_id, raw_detail);
                    crate::desk_log_warn!(
                        "cloud",
                        "OAuth step {} failed for '{provider_id}': {detail}",
                        step_idx + 1
                    );
                    return Err(CloudError::ProcessFailed {
                        tool: "rclone".to_string(),
                        detail,
                    });
                }

                let trimmed = output.stdout.trim();
                if trimmed.is_empty() {
                    crate::desk_log_info!(
                        "cloud",
                        "OAuth state machine completed for '{provider_id}' in {} step(s)",
                        step_idx + 1
                    );
                    return Ok(());
                }

                let resp: RcloneConfigStepResponse =
                    serde_json::from_str(trimmed).map_err(|e| {
                        let clean = sanitize_rclone_output(trimmed);
                        crate::desk_log_warn!(
                            "cloud",
                            "Failed to parse rclone config JSON for '{provider_id}': {e} ({clean})"
                        );
                        CloudError::InvalidData(format!("Invalid rclone OAuth response: {e}"))
                    })?;

                if !resp.error.trim().is_empty() {
                    let clean_err = sanitize_rclone_output(resp.error.trim());
                    if provider_id == "onedrive" {
                        if let Some((retry_state, mut remaining)) = pending_drive_retry.take() {
                            if !remaining.is_empty() {
                                let next_drive = remaining.remove(0);
                                crate::desk_log_warn!(
                                    "cloud",
                                    "OneDrive drive candidate failed ({clean_err}); retrying next candidate ({} remaining)",
                                    remaining.len()
                                );
                                if !remaining.is_empty() {
                                    pending_drive_retry = Some((retry_state.clone(), remaining));
                                }
                                step_args = build_oauth_continue_args(
                                    remote_name,
                                    &retry_state,
                                    &next_drive,
                                );
                                continue;
                            }
                        }
                    }
                    let detail = format_oauth_error_detail(provider_id, clean_err);
                    crate::desk_log_warn!(
                        "cloud",
                        "rclone reported OAuth error for '{provider_id}': {detail}"
                    );
                    return Err(CloudError::ProcessFailed {
                        tool: "rclone".to_string(),
                        detail,
                    });
                }

                if resp.state.trim().is_empty() {
                    crate::desk_log_info!(
                        "cloud",
                        "OAuth state machine completed for '{provider_id}' in {} step(s)",
                        step_idx + 1
                    );
                    return Ok(());
                }

                let option_name = resp
                    .option
                    .as_ref()
                    .map(|o| o.name.as_str())
                    .unwrap_or("<none>");
                crate::desk_log_info!(
                    "cloud",
                    "OAuth step {} for '{provider_id}': answering prompt '{option_name}'",
                    step_idx + 1
                );

                let answer = if provider_id == "onedrive" && option_name == "config_driveid" {
                    let opt = resp
                        .option
                        .as_ref()
                        .ok_or_else(|| CloudError::ProcessFailed {
                            tool: "rclone".to_string(),
                            detail: "OneDrive did not return a selectable drive ID.".to_string(),
                        })?;
                    let labels: Vec<&str> = opt
                        .examples
                        .iter()
                        .map(|e| e.help.trim())
                        .filter(|h| !h.is_empty())
                        .collect();
                    let mut candidates = ordered_onedrive_drive_candidates(opt);
                    crate::desk_log_info!(
                        "cloud",
                        "OneDrive returned {} drive candidate(s): [{}]",
                        candidates.len(),
                        labels.join(", ")
                    );
                    if candidates.is_empty() {
                        return Err(CloudError::ProcessFailed {
                            tool: "rclone".to_string(),
                            detail: "OneDrive did not return a selectable drive ID.".to_string(),
                        });
                    }
                    let first = candidates.remove(0);
                    pending_drive_retry = if candidates.is_empty() {
                        None
                    } else {
                        Some((resp.state.clone(), candidates))
                    };
                    first
                } else {
                    pending_drive_retry = None;
                    choose_oauth_step_answer(provider_id, resp.option.as_ref())?
                };
                step_args = build_oauth_continue_args(remote_name, &resp.state, &answer);
            }

            Err(CloudError::ProcessFailed {
                tool: "rclone".to_string(),
                detail: format!(
                    "OAuth configuration exceeded {MAX_OAUTH_STEPS} steps without completing."
                ),
            })
        })();

        if flow_result.is_err() {
            let _ = self.delete_remote(remote_name);
        }

        flow_result
    }

    fn run_cancellable_oauth_step(
        &self,
        sub_args: &[String],
        deadline: Instant,
    ) -> Result<ProcessOutput, CloudError> {
        if OAUTH_CANCELLED.load(Ordering::SeqCst) {
            return Err(CloudError::Cancelled);
        }

        let mut args = self.base_args();
        args.extend(sub_args.iter().cloned());

        let mut cmd = Command::new(&self.exe_path);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            cmd.creation_flags(crate::cloud::runner::CREATE_NO_WINDOW);
        }

        let mut child: Child = cmd.spawn().map_err(|e| CloudError::ProcessFailed {
            tool: "rclone".to_string(),
            detail: format!("Failed to start OAuth flow: {e}"),
        })?;

        // Drain stdout and stderr concurrently so child pipe buffers never fill and deadlock.
        let stdout_handle = child.stdout.take().map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                String::from_utf8_lossy(&buf).into_owned()
            })
        });
        let stderr_handle = child.stderr.take().map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                String::from_utf8_lossy(&buf).into_owned()
            })
        });

        let pid = child.id();
        if let Ok(mut guard) = ACTIVE_OAUTH_CHILD.lock() {
            *guard = Some(ActiveOAuthProcess { child_pid: pid });
        }

        let wait_result = loop {
            if OAUTH_CANCELLED.load(Ordering::SeqCst) {
                let _ = child.kill();
                let _ = child.wait();
                break Err(CloudError::Cancelled);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break Err(CloudError::ProcessFailed {
                    tool: "rclone".to_string(),
                    detail: "OAuth authorization timed out after 5 minutes.".to_string(),
                });
            }
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status.code()),
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => {
                    break Err(CloudError::ProcessFailed {
                        tool: "rclone".to_string(),
                        detail: format!("Failed while waiting for OAuth process: {e}"),
                    });
                }
            }
        };

        if let Ok(mut guard) = ACTIVE_OAUTH_CHILD.lock() {
            *guard = None;
        }

        let stdout = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        wait_result.map(|status_code| ProcessOutput {
            status_code,
            stdout,
            stderr,
        })
    }

    /// Removes a remote section from the isolated `rclone.conf`.
    pub fn delete_remote(&self, remote_name: &str) -> Result<(), CloudError> {
        let args = vec![
            "config".to_string(),
            "delete".to_string(),
            remote_name.to_string(),
        ];
        self.run_checked(&args)?;
        Ok(())
    }

    /// Verifies remote connectivity via `rclone lsd <remote>:<path>`.
    pub fn test_connection(&self, remote_name: &str, remote_path: &str) -> Result<(), CloudError> {
        let target = remote_spec(remote_name, remote_path);
        let args = vec![
            "lsd".to_string(),
            target,
            "--max-depth".to_string(),
            "1".to_string(),
        ];
        // `lsd` on a not-yet-created subfolder can fail; test root remote if subpath fails.
        if let Err(err) = self.run_checked(&args) {
            if matches!(err, CloudError::AuthExpired(_)) {
                return Err(err);
            }
            let root = remote_spec(remote_name, "");
            let root_args = vec![
                "lsd".to_string(),
                root,
                "--max-depth".to_string(),
                "1".to_string(),
            ];
            self.run_checked(&root_args)?;
        }
        Ok(())
    }

    /// Copies immutable files (such as `.manifest` files) without overwriting
    /// files that already exist on the destination (`--ignore-existing`).
    pub fn copy_ignore_existing(
        &self,
        source: &str,
        destination: &str,
        app_id: Option<u32>,
        mut on_progress: Option<&mut dyn FnMut(CloudTransferProgress)>,
    ) -> Result<(), CloudError> {
        let mut args = vec![
            "copy".to_string(),
            source.to_string(),
            destination.to_string(),
            "--ignore-existing".to_string(),
            "--fast-list".to_string(),
            "--transfers=8".to_string(),
            "--checkers=16".to_string(),
            "--use-json-log".to_string(),
            "--stats=500ms".to_string(),
            "--stats-log-level=NOTICE".to_string(),
        ];
        self.append_provider_transfer_flags(&mut args);
        self.run_transfer(&args, app_id, &mut on_progress)
    }

    /// Copies a directory tree (`rclone copy`) without deleting extra files on
    /// the destination, suitable for batched mutable artifact uploads.
    pub fn copy_dir(
        &self,
        source: &str,
        destination: &str,
        app_id: Option<u32>,
        mut on_progress: Option<&mut dyn FnMut(CloudTransferProgress)>,
    ) -> Result<(), CloudError> {
        let mut args = vec![
            "copy".to_string(),
            source.to_string(),
            destination.to_string(),
            "--fast-list".to_string(),
            "--transfers=8".to_string(),
            "--checkers=16".to_string(),
            "--use-json-log".to_string(),
            "--stats=500ms".to_string(),
            "--stats-log-level=NOTICE".to_string(),
        ];
        self.append_provider_transfer_flags(&mut args);
        self.run_transfer(&args, app_id, &mut on_progress)
    }

    /// Synchronizes a directory tree (`rclone sync`).
    pub fn sync_dir(
        &self,
        source: &str,
        destination: &str,
        app_id: Option<u32>,
        mut on_progress: Option<&mut dyn FnMut(CloudTransferProgress)>,
    ) -> Result<(), CloudError> {
        let mut args = vec![
            "sync".to_string(),
            source.to_string(),
            destination.to_string(),
            "--fast-list".to_string(),
            "--transfers=8".to_string(),
            "--checkers=16".to_string(),
            "--use-json-log".to_string(),
            "--stats=500ms".to_string(),
            "--stats-log-level=NOTICE".to_string(),
        ];
        self.append_provider_transfer_flags(&mut args);
        self.run_transfer(&args, app_id, &mut on_progress)
    }

    /// Copies a single file (`rclone copyto --no-traverse`) while streaming
    /// live progress updates for single-archive transfers.
    pub fn copy_file_with_progress(
        &self,
        source: &str,
        destination: &str,
        app_id: Option<u32>,
        mut on_progress: Option<&mut dyn FnMut(CloudTransferProgress)>,
    ) -> Result<(), CloudError> {
        let mut args = vec![
            "copyto".to_string(),
            source.to_string(),
            destination.to_string(),
            "--no-traverse".to_string(),
            "--use-json-log".to_string(),
            "--stats=500ms".to_string(),
            "--stats-log-level=NOTICE".to_string(),
        ];
        self.append_provider_transfer_flags(&mut args);
        self.run_transfer(&args, app_id, &mut on_progress)
    }

    /// Copies a single file (`rclone copyto --no-traverse`).
    pub fn copy_file(&self, source: &str, destination: &str) -> Result<(), CloudError> {
        let mut args = vec![
            "copyto".to_string(),
            source.to_string(),
            destination.to_string(),
            "--no-traverse".to_string(),
        ];
        self.append_provider_transfer_flags(&mut args);
        self.run_checked(&args)?;
        Ok(())
    }

    /// Probes and copies a single optional remote file with `--retries 1` and `--no-traverse`.
    ///
    /// Returns `Ok(true)` if the file was copied, `Ok(false)` ONLY when rclone
    /// reports that the remote file/directory does not exist, or `Err(..)` on
    /// expired auth, network, permission, or other failures so callers never
    /// mistake transient outages for an absent remote file.
    pub fn copy_file_optional(&self, source: &str, destination: &str) -> Result<bool, CloudError> {
        self.ensure_config_parent()?;
        let mut args = self.base_args();
        args.extend([
            "copyto".to_string(),
            source.to_string(),
            destination.to_string(),
            "--no-traverse".to_string(),
            "--retries".to_string(),
            "1".to_string(),
        ]);
        let output = self
            .runner
            .run(&self.exe_path, &args, None)
            .map_err(|detail| CloudError::ProcessFailed {
                tool: "rclone".to_string(),
                detail: sanitize_rclone_output(&detail),
            })?;
        if output.success() {
            return Ok(true);
        }
        let combined = format!("{}\n{}", output.stderr, output.stdout);
        if is_auth_expired_message(&combined) {
            return Err(CloudError::AuthExpired(sanitize_rclone_output(
                output.stderr.trim(),
            )));
        }
        if is_rclone_not_found(output.status_code, &combined) {
            crate::desk_log_debug!(
                "cloud",
                "sm=rclone_probe op=copy_file_optional state=absent status={:?}",
                output.status_code
            );
            return Ok(false);
        }
        let detail = if output.stderr.trim().is_empty() {
            format!("rclone exited with status {:?}", output.status_code)
        } else {
            sanitize_rclone_output(output.stderr.trim())
        };
        crate::desk_log_warn!(
            "cloud",
            "sm=rclone_probe op=copy_file_optional state=error status={:?} detail={}",
            output.status_code,
            detail
        );
        Err(CloudError::ProcessFailed {
            tool: "rclone".to_string(),
            detail,
        })
    }

    /// Deletes a single optional remote file with `--retries 1`, ignoring missing files.
    pub fn delete_file_optional(&self, target: &str) -> Result<bool, CloudError> {
        let args = vec![
            "deletefile".to_string(),
            target.to_string(),
            "--retries".to_string(),
            "1".to_string(),
        ];
        match self.run_checked(&args) {
            Ok(_) => Ok(true),
            Err(CloudError::AuthExpired(msg)) => Err(CloudError::AuthExpired(msg)),
            Err(_) => Ok(false),
        }
    }

    /// Copies an optional remote directory with `--retries 1` and `--fast-list`.
    ///
    /// Returns `Ok(true)` if the directory was copied, `Ok(false)` when it does
    /// not exist yet, or `Err(CloudError::AuthExpired(..))` on expired OAuth.
    pub fn copy_dir_optional(&self, source: &str, destination: &str) -> Result<bool, CloudError> {
        let args = vec![
            "copy".to_string(),
            source.to_string(),
            destination.to_string(),
            "--fast-list".to_string(),
            "--retries".to_string(),
            "1".to_string(),
        ];
        match self.run_checked(&args) {
            Ok(_) => Ok(true),
            Err(CloudError::AuthExpired(msg)) => Err(CloudError::AuthExpired(msg)),
            Err(_) => Ok(false),
        }
    }

    /// Lists entries at `remote_target` as structured JSON (`rclone lsjson`).
    pub fn list_remote_json(
        &self,
        remote_target: &str,
    ) -> Result<Vec<RcloneListEntry>, CloudError> {
        let args = vec!["lsjson".to_string(), remote_target.to_string()];
        let stdout = self.run_checked(&args)?;
        let trimmed = stdout.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_str(trimmed)
            .map_err(|e| CloudError::InvalidData(format!("rclone lsjson parse failed: {e}")))
    }

    fn run_transfer(
        &self,
        sub_args: &[String],
        app_id: Option<u32>,
        on_progress: &mut Option<&mut dyn FnMut(CloudTransferProgress)>,
    ) -> Result<(), CloudError> {
        if is_sync_cancelled() {
            return Err(CloudError::Cancelled);
        }
        self.ensure_config_parent()?;
        let mut args = self.base_args();
        args.extend(sub_args.iter().cloned());

        let mut last_error: Option<String> = None;
        let mut auth_expired: Option<String> = None;

        let output = self
            .runner
            .run_streaming(
                &self.exe_path,
                &args,
                None,
                &mut |line| match parse_json_log_line(line, app_id) {
                    RcloneLogEvent::Progress(p) => {
                        if let Some(cb) = on_progress.as_mut() {
                            cb(p);
                        }
                    }
                    RcloneLogEvent::AuthExpired(msg) => {
                        if auth_expired.is_none() {
                            auth_expired = Some(msg);
                        }
                    }
                    RcloneLogEvent::Error(msg) => {
                        last_error = Some(msg);
                    }
                    RcloneLogEvent::Ignored => {}
                },
            )
            .map_err(|detail| CloudError::ProcessFailed {
                tool: "rclone".to_string(),
                detail: sanitize_rclone_output(&detail),
            })?;

        if is_sync_cancelled() {
            return Err(CloudError::Cancelled);
        }

        if let Some(msg) = auth_expired {
            return Err(CloudError::AuthExpired(msg));
        }

        if !output.success() {
            let combined = format!("{}\n{}", output.stderr, output.stdout);
            if is_auth_expired_message(&combined) {
                return Err(CloudError::AuthExpired(sanitize_rclone_output(
                    output.stderr.trim(),
                )));
            }
            let detail = last_error.unwrap_or_else(|| {
                if output.stderr.trim().is_empty() {
                    format!("rclone exited with status {:?}", output.status_code)
                } else {
                    sanitize_rclone_output(output.stderr.trim())
                }
            });
            return Err(CloudError::ProcessFailed {
                tool: "rclone".to_string(),
                detail,
            });
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::runner::ProcessOutput;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    #[derive(Clone)]
    struct MockRunner {
        captured: Arc<Mutex<Vec<Vec<String>>>>,
        output: ProcessOutput,
    }

    impl MockRunner {
        fn new(output: ProcessOutput) -> Self {
            Self {
                captured: Arc::new(Mutex::new(Vec::new())),
                output,
            }
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.captured.lock().unwrap().clone()
        }
    }

    impl ProcessRunner for MockRunner {
        fn run(
            &self,
            _program: &Path,
            args: &[String],
            _cwd: Option<&Path>,
        ) -> Result<ProcessOutput, String> {
            self.captured.lock().unwrap().push(args.to_vec());
            Ok(self.output.clone())
        }
    }

    #[test]
    fn parse_json_log_line_extracts_progress_auth_and_ignores_malformed() {
        let stats_line = r#"{"level":"notice","msg":"Transferred","stats":{"bytes":512,"totalBytes":1024,"speed":256.5,"eta":2.0,"transferring":[{"name":"save.dat"}]}}"#;
        assert_eq!(
            parse_json_log_line(stats_line, Some(620)),
            RcloneLogEvent::Progress(CloudTransferProgress {
                app_id: Some(620),
                transferred_bytes: 512,
                total_bytes: 1024,
                speed_bps: 256,
                eta_secs: Some(2),
                current_file: Some("save.dat".to_string()),
            })
        );

        let auth_line = r#"{"level":"error","msg":"oauth2: cannot fetch token: 400 Bad Request invalid_grant"}"#;
        assert!(matches!(
            parse_json_log_line(auth_line, None),
            RcloneLogEvent::AuthExpired(_)
        ));

        assert_eq!(
            parse_json_log_line("not json at all", None),
            RcloneLogEvent::Ignored
        );
        assert_eq!(
            parse_json_log_line("{broken json", None),
            RcloneLogEvent::Ignored
        );
    }

    #[test]
    fn sanitize_rclone_output_redacts_tokens_passwords_and_signatures() {
        let raw = r#"error: {"access_token":"ya29.secret","refresh_token":"1//abc"} Authorization: Bearer eyJhbGci.123 https://r2.example.com/file?X-Amz-Signature=deadbeef&other=1 pass=hunter2"#;
        let clean = sanitize_rclone_output(raw);
        assert!(!clean.contains("ya29.secret"));
        assert!(!clean.contains("1//abc"));
        assert!(!clean.contains("eyJhbGci.123"));
        assert!(!clean.contains("deadbeef"));
        assert!(!clean.contains("hunter2"));
        assert!(clean.contains("[REDACTED]"));
        assert!(clean.contains("other=1"));
    }

    #[test]
    fn copy_ignore_existing_passes_config_ignore_existing_and_json_log() {
        let _lock = crate::cloud::runner::SYNC_CANCEL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::cloud::runner::reset_sync_cancel();
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: String::new(),
            stderr: r#"{"level":"notice","msg":"stats","stats":{"bytes":100,"totalBytes":100,"speed":50.0,"eta":0.0,"transferring":[{"name":"1_2.manifest"}]}}"#.to_string(),
        });
        let adapter = RcloneAdapter::new(
            PathBuf::from("rclone.exe"),
            cfg_path.clone(),
            runner.clone(),
        );

        let mut seen = Vec::new();
        let mut cb = |p: CloudTransferProgress| seen.push(p);
        adapter
            .copy_ignore_existing(
                "C:/src",
                "aether-cloud:AetherCloud/aether/apps/620/manifests",
                Some(620),
                Some(&mut cb),
            )
            .unwrap();

        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].transferred_bytes, 100);

        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0][0], "--config");
        assert_eq!(calls[0][1], cfg_path.to_string_lossy());
        assert!(calls[0].contains(&"--ignore-existing".to_string()));
        assert!(calls[0].contains(&"--use-json-log".to_string()));
    }

    #[test]
    fn s3_config_deserializes_legacy_json_with_bucket_field() {
        let json = r#"{
            "provider": "s3",
            "endpoint": "https://acct.r2.cloudflarestorage.com",
            "region": "auto",
            "access_key_id": "AKIA",
            "secret_access_key": "SECRET",
            "bucket": "aether"
        }"#;
        let parsed: CloudProviderConfig = serde_json::from_str(json).unwrap();
        assert_eq!(
            parsed,
            CloudProviderConfig::S3 {
                endpoint: "https://acct.r2.cloudflarestorage.com".to_string(),
                region: Some("auto".to_string()),
                access_key_id: "AKIA".to_string(),
                secret_access_key: "SECRET".to_string(),
            }
        );
    }

    #[test]
    fn configure_non_interactive_builds_s3_and_local_args() {
        let s3 = CloudProviderConfig::S3 {
            endpoint: "https://acct.r2.cloudflarestorage.com".to_string(),
            region: Some("auto".to_string()),
            access_key_id: "AKIA".to_string(),
            secret_access_key: "SECRET".to_string(),
        };
        let args = build_non_interactive_config_args("aether-cloud", &s3).unwrap();
        assert!(args.contains(&"s3".to_string()));
        assert!(args.contains(&"--non-interactive".to_string()));
        assert!(args.contains(&"endpoint=https://acct.r2.cloudflarestorage.com".to_string()));
        assert!(!args
            .iter()
            .any(|arg| arg.contains("AKIA") || arg.contains("SECRET")));

        let local = CloudProviderConfig::Local {
            path: r"D:\Backups".to_string(),
        };
        let local_args = build_non_interactive_config_args("aether-cloud", &local).unwrap();
        assert!(local_args.contains(&"alias".to_string()));
        assert!(local_args.contains(&r"remote=D:\Backups".to_string()));
    }

    #[test]
    fn configure_non_interactive_writes_s3_ini_without_argv_secrets() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        fs::write(&cfg_path, "[other-remote]\ntype = local\n").unwrap();
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        });
        let adapter = RcloneAdapter::new(
            PathBuf::from("rclone.exe"),
            cfg_path.clone(),
            runner.clone(),
        );
        let s3 = CloudProviderConfig::S3 {
            endpoint: "https://acct.r2.cloudflarestorage.com".to_string(),
            region: Some("auto".to_string()),
            access_key_id: "AKIA_TEST_KEY".to_string(),
            secret_access_key: "SECRET_TEST_VALUE".to_string(),
        };
        adapter
            .configure_non_interactive("aether-cloud", &s3)
            .unwrap();
        assert!(
            runner.calls().is_empty(),
            "S3 secrets must never be passed on argv"
        );
        let written = fs::read_to_string(&cfg_path).unwrap();
        assert!(written.contains("[other-remote]"));
        assert!(written.contains("[aether-cloud]"));
        assert!(written.contains("access_key_id = AKIA_TEST_KEY"));
        assert!(written.contains("secret_access_key = SECRET_TEST_VALUE"));
    }

    #[test]
    fn oauth_state_machine_handles_multi_step_onedrive_flow() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        });
        let adapter = RcloneAdapter::new(PathBuf::from("rclone.exe"), cfg_path, runner.clone());

        let responses = [
            r#"{"State":"*oauth-islocal,choose_type,,","Option":{"Name":"config_is_local","Default":true},"Error":""}"#,
            r#"{"State":"choose_type","Option":{"Name":"config_type","Default":"onedrive"},"Error":""}"#,
            r#"{"State":"driveid","Option":{"Name":"config_driveid","Default":"","Examples":[{"Value":"b!drive-123","Help":"Personal"}]},"Error":""}"#,
            r#"{"State":"driveok","Option":{"Name":"config_drive_ok","Default":true},"Error":""}"#,
            r#"{"State":"","Option":null,"Error":""}"#,
        ];
        let mut idx = 0usize;
        let mut captured_steps: Vec<Vec<String>> = Vec::new();

        adapter
            .configure_oauth_with_step_runner(
                "aether-cloud",
                &CloudProviderConfig::OneDrive,
                |args| {
                    captured_steps.push(args.to_vec());
                    let stdout = responses[idx].to_string();
                    idx += 1;
                    Ok(ProcessOutput {
                        status_code: Some(0),
                        stdout,
                        stderr: String::new(),
                    })
                },
            )
            .unwrap();

        assert_eq!(captured_steps.len(), 5);
        assert_eq!(
            captured_steps[0],
            vec![
                "config",
                "create",
                "aether-cloud",
                "onedrive",
                "--non-interactive"
            ]
        );
        assert_eq!(
            captured_steps[1],
            vec![
                "config",
                "update",
                "aether-cloud",
                "--non-interactive",
                "--continue",
                "--state",
                "*oauth-islocal,choose_type,,",
                "--result",
                "true"
            ]
        );
        assert_eq!(
            captured_steps[2],
            vec![
                "config",
                "update",
                "aether-cloud",
                "--non-interactive",
                "--continue",
                "--state",
                "choose_type",
                "--result",
                "onedrive"
            ]
        );
        assert_eq!(
            captured_steps[3],
            vec![
                "config",
                "update",
                "aether-cloud",
                "--non-interactive",
                "--continue",
                "--state",
                "driveid",
                "--result",
                "b!drive-123"
            ]
        );
        assert_eq!(
            captured_steps[4],
            vec![
                "config",
                "update",
                "aether-cloud",
                "--non-interactive",
                "--continue",
                "--state",
                "driveok",
                "--result",
                "true"
            ]
        );
        assert!(
            runner.calls().is_empty(),
            "delete_remote should not run on success"
        );
    }

    #[test]
    fn oauth_state_machine_passes_drive_client_credentials_and_team_drive_false() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        });
        let adapter = RcloneAdapter::new(PathBuf::from("rclone.exe"), cfg_path, runner);

        // Verify JSON deserialization works with both omitted and camelCase fields.
        let omitted: CloudProviderConfig = serde_json::from_str(r#"{"provider":"drive"}"#).unwrap();
        assert_eq!(
            omitted,
            CloudProviderConfig::Drive {
                client_id: None,
                client_secret: None,
            }
        );
        let custom: CloudProviderConfig = serde_json::from_str(
            r#"{"provider":"drive","clientId":"my-client-id","clientSecret":"my-secret"}"#,
        )
        .unwrap();

        let responses = [
            r#"{"State":"*oauth-islocal,teamdrive,,","Option":{"Name":"config_is_local","Default":true},"Error":""}"#,
            r#"{"State":"teamdrive","Option":{"Name":"config_team_drive","Default":false},"Error":""}"#,
            r#"{"State":"","Option":null,"Error":""}"#,
        ];
        let mut idx = 0usize;
        let mut captured_steps: Vec<Vec<String>> = Vec::new();

        adapter
            .configure_oauth_with_step_runner("aether-cloud", &custom, |args| {
                captured_steps.push(args.to_vec());
                let stdout = responses[idx].to_string();
                idx += 1;
                Ok(ProcessOutput {
                    status_code: Some(0),
                    stdout,
                    stderr: String::new(),
                })
            })
            .unwrap();

        assert_eq!(captured_steps.len(), 3);
        assert!(captured_steps[0].contains(&"client_id=my-client-id".to_string()));
        assert!(captured_steps[0].contains(&"client_secret=my-secret".to_string()));
        assert!(captured_steps[0].contains(&"--non-interactive".to_string()));
        assert_eq!(
            captured_steps[2],
            vec![
                "config",
                "update",
                "aether-cloud",
                "--non-interactive",
                "--continue",
                "--state",
                "teamdrive",
                "--result",
                "false"
            ]
        );
    }

    #[test]
    fn oauth_state_machine_fails_fast_on_json_error_and_cleans_up_remote() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        });
        let adapter = RcloneAdapter::new(PathBuf::from("rclone.exe"), cfg_path, runner.clone());

        let err = adapter
            .configure_oauth_with_step_runner("aether-cloud", &CloudProviderConfig::OneDrive, |_| {
                Ok(ProcessOutput {
                    status_code: Some(0),
                    stdout: r#"{"State":"choose_type","Option":null,"Error":"oauth failed client_secret=supersecret"}"#.to_string(),
                    stderr: String::new(),
                })
            })
            .unwrap_err();

        let msg = err.to_string();
        assert!(msg.contains("oauth failed"));
        assert!(!msg.contains("supersecret"));
        assert!(msg.contains("[REDACTED]"));

        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].contains(&"delete".to_string()));
        assert!(calls[0].contains(&"aether-cloud".to_string()));
    }

    #[test]
    fn cloud_error_cancelled_formats_with_space_after_colon() {
        assert_eq!(
            CloudError::Cancelled.to_string(),
            "CANCELLED: Operation cancelled by user."
        );
    }

    #[test]
    fn onedrive_prefers_personal_drive_and_retries_fallback_candidate() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        });
        let adapter = RcloneAdapter::new(PathBuf::from("rclone.exe"), cfg_path, runner);

        let mut step = 0usize;
        let mut chosen_ids = Vec::new();
        adapter
            .configure_oauth_with_step_runner("aether-cloud", &CloudProviderConfig::OneDrive, |args| {
                step += 1;
                if let Some(pos) = args.iter().position(|a| a == "--result") {
                    if let Some(val) = args.get(pos + 1) {
                        chosen_ids.push(val.clone());
                    }
                }
                let stdout = match step {
                    1 => r#"{"State":"driveid","Option":{"Name":"config_driveid","Default":"b!broken-business","Examples":[{"Value":"b!broken-business","Help":"OneDrive (business)"},{"Value":"1234567890abcdef","Help":"OneDrive (personal)"}]},"Error":""}"#.to_string(),
                    2 => r#"{"State":"driveid","Option":null,"Error":"Failed to query root for drive: ObjectHandle is Invalid"}"#.to_string(),
                    3 => r#"{"State":"","Option":null,"Error":""}"#.to_string(),
                    _ => panic!("unexpected step {step}"),
                };
                Ok(ProcessOutput {
                    status_code: Some(0),
                    stdout,
                    stderr: String::new(),
                })
            })
            .unwrap();

        assert_eq!(chosen_ids, vec!["1234567890abcdef", "b!broken-business"]);
    }

    #[test]
    fn onedrive_object_handle_invalid_adds_actionable_hint() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        });
        let adapter = RcloneAdapter::new(PathBuf::from("rclone.exe"), cfg_path, runner);

        let mut step = 0usize;
        let err = adapter
            .configure_oauth_with_step_runner("aether-cloud", &CloudProviderConfig::OneDrive, |_| {
                step += 1;
                let stdout = match step {
                    1 => r#"{"State":"driveid","Option":{"Name":"config_driveid","Default":"b!only-drive","Examples":[{"Value":"b!only-drive","Help":"OneDrive (business)"}]},"Error":""}"#.to_string(),
                    2 => r#"{"State":"driveid","Option":null,"Error":"Failed to query root for drive \"b!only-drive\": ObjectHandle is Invalid"}"#.to_string(),
                    _ => panic!("unexpected step {step}"),
                };
                Ok(ProcessOutput {
                    status_code: Some(0),
                    stdout,
                    stderr: String::new(),
                })
            })
            .unwrap_err();

        let msg = err.to_string();
        assert!(msg.contains("ObjectHandle is Invalid"));
        assert!(msg.contains("onedrive.live.com"));
    }

    #[test]
    fn copy_file_optional_uses_single_retry_and_returns_false_when_missing() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(3),
            stdout: String::new(),
            stderr: "Failed to copyto: object not found".to_string(),
        });
        let adapter = RcloneAdapter::new(PathBuf::from("rclone.exe"), cfg_path, runner.clone());

        let found = adapter
            .copy_file_optional("remote:saves/.aether_meta/620.json", "meta.json")
            .unwrap();
        assert!(!found);

        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].windows(2).any(|w| w == ["--retries", "1"]));
    }

    #[test]
    fn copy_file_optional_returns_error_on_network_failure() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(1),
            stdout: String::new(),
            stderr: "Failed to copyto: dial tcp: connection reset by peer".to_string(),
        });
        let adapter = RcloneAdapter::new(PathBuf::from("rclone.exe"), cfg_path, runner);

        let err = adapter
            .copy_file_optional("remote:AetherCloud/index.json", "index.json")
            .unwrap_err();
        assert!(matches!(err, CloudError::ProcessFailed { .. }));
    }

    #[test]
    fn copy_dir_passes_concurrency_flags_and_streams_progress_live() {
        use crate::cloud::runner::{reset_sync_cancel, SYNC_CANCEL_TEST_LOCK};
        let _lock = SYNC_CANCEL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        reset_sync_cancel();

        struct StreamingMockRunner {
            captured: Arc<Mutex<Vec<Vec<String>>>>,
            lines: Vec<String>,
        }

        impl ProcessRunner for StreamingMockRunner {
            fn run(
                &self,
                _program: &Path,
                _args: &[String],
                _cwd: Option<&Path>,
            ) -> Result<ProcessOutput, String> {
                panic!("run_transfer should call run_streaming, not run");
            }

            fn run_streaming(
                &self,
                _program: &Path,
                args: &[String],
                _cwd: Option<&Path>,
                on_line: &mut dyn FnMut(&str),
            ) -> Result<ProcessOutput, String> {
                self.captured.lock().unwrap().push(args.to_vec());
                for line in &self.lines {
                    on_line(line);
                }
                Ok(ProcessOutput {
                    status_code: Some(0),
                    stdout: String::new(),
                    stderr: self.lines.join("\n"),
                })
            }
        }

        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let runner = StreamingMockRunner {
            captured: captured.clone(),
            lines: vec![
                r#"{"level":"notice","msg":"stats","stats":{"bytes":256,"totalBytes":1024,"speed":128.0,"eta":6.0,"transferring":[{"name":"620.lua"}]}}"#.to_string(),
                r#"{"level":"notice","msg":"stats","stats":{"bytes":1024,"totalBytes":1024,"speed":256.0,"eta":0.0,"transferring":[{"name":"620.lua"}]}}"#.to_string(),
            ],
        };
        let adapter = RcloneAdapter::new(PathBuf::from("rclone.exe"), cfg_path, runner);

        let mut seen = Vec::new();
        let mut cb = |p: CloudTransferProgress| seen.push(p);
        adapter
            .copy_dir(
                "C:/staging",
                "aether-cloud:AetherCloud/aether",
                None,
                Some(&mut cb),
            )
            .unwrap();

        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].transferred_bytes, 256);
        assert_eq!(seen[1].transferred_bytes, 1024);

        let calls = captured.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].contains(&"copy".to_string()));
        assert!(calls[0].contains(&"--transfers=8".to_string()));
        assert!(calls[0].contains(&"--checkers=16".to_string()));
        assert!(calls[0].contains(&"--stats=500ms".to_string()));
        assert!(!calls[0].iter().any(|a| a.starts_with("--timeout")));
        assert!(!calls[0].iter().any(|a| a.starts_with("--contimeout")));
    }

    #[test]
    fn run_transfer_returns_cancelled_when_sync_cancel_flag_is_set() {
        use crate::cloud::runner::{
            cancel_active_sync_process, reset_sync_cancel, SYNC_CANCEL_TEST_LOCK,
        };
        let _lock = SYNC_CANCEL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        struct CancellingRunner;
        impl ProcessRunner for CancellingRunner {
            fn run(
                &self,
                _program: &Path,
                _args: &[String],
                _cwd: Option<&Path>,
            ) -> Result<ProcessOutput, String> {
                cancel_active_sync_process();
                Ok(ProcessOutput {
                    status_code: Some(1),
                    stdout: String::new(),
                    stderr: "terminated".to_string(),
                })
            }
        }

        reset_sync_cancel();
        let tmp = TempDir::new().unwrap();
        let adapter = RcloneAdapter::new(
            PathBuf::from("rclone.exe"),
            tmp.path().join("rclone.conf"),
            CancellingRunner,
        );
        let err = adapter
            .copy_dir("C:/staging", "aether-cloud:AetherCloud/aether", None, None)
            .unwrap_err();
        assert_eq!(err, CloudError::Cancelled);
        reset_sync_cancel();
    }

    #[test]
    fn drive_oauth_always_sets_drive_file_scope_and_uses_builtin_credentials_when_present() {
        let omitted = CloudProviderConfig::Drive {
            client_id: None,
            client_secret: None,
        };
        let args = build_oauth_create_args("aether-cloud", &omitted);
        assert!(args.contains(&"scope=drive.file".to_string()));
        let (def_id, def_secret) = builtin_drive_oauth_credentials();
        if let (Some(id), Some(secret)) = (def_id, def_secret) {
            assert!(args.contains(&format!("client_id={id}")));
            assert!(args.contains(&format!("client_secret={secret}")));
        } else {
            assert!(!args.iter().any(|a| a.starts_with("client_id=")));
            assert!(!args.iter().any(|a| a.starts_with("client_secret=")));
        }

        let whitespace = CloudProviderConfig::Drive {
            client_id: Some("   ".to_string()),
            client_secret: Some("\t".to_string()),
        };
        let ws_args = build_oauth_create_args("aether-cloud", &whitespace);
        assert_eq!(args, ws_args);
    }

    #[test]
    fn drive_oauth_user_credentials_override_builtin_defaults() {
        let custom = CloudProviderConfig::Drive {
            client_id: Some(" custom-id ".to_string()),
            client_secret: Some(" custom-secret ".to_string()),
        };
        let args = build_oauth_create_args("aether-cloud", &custom);
        assert!(args.contains(&"scope=drive.file".to_string()));
        assert!(args.contains(&"client_id=custom-id".to_string()));
        assert!(args.contains(&"client_secret=custom-secret".to_string()));
    }

    #[test]
    fn sanitize_rclone_output_scrubs_cli_client_secret_and_formats_drive_rate_limit() {
        let raw = r#"rclone config create aether-cloud drive scope=drive.file client_id=abc client_secret=GOCSPX-secret-12345 --non-interactive"#;
        let clean = sanitize_rclone_output(raw);
        assert!(!clean.contains("GOCSPX-secret-12345"));
        assert!(clean.contains("client_secret=[REDACTED]"));
        assert!(clean.contains("client_id=abc"));

        let quoted = r#"args: client_secret="GOCSPX-quoted-999""#;
        let clean_quoted = sanitize_rclone_output(quoted);
        assert!(!clean_quoted.contains("GOCSPX-quoted-999"));
        assert!(clean_quoted.contains("client_secret=[REDACTED]"));

        let hint = format_oauth_error_detail(
            "drive",
            "googleapi: Error 403: Rate Limit Exceeded, rate_limit_exceeded".to_string(),
        );
        assert!(hint.contains("rate_limit_exceeded"));
        assert!(hint.contains("Advanced OAuth"));
    }

    #[test]
    fn copy_dir_optional_uses_single_retry_and_returns_false_when_missing() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("rclone.conf");
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(3),
            stdout: String::new(),
            stderr: "Failed to copy: directory not found".to_string(),
        });
        let adapter = RcloneAdapter::new(PathBuf::from("rclone.exe"), cfg_path, runner.clone());

        let found = adapter
            .copy_dir_optional("remote:saves/.aether_meta", "probe_dir")
            .unwrap();
        assert!(!found);

        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].contains(&"copy".to_string()));
        assert!(calls[0].windows(2).any(|w| w == ["--retries", "1"]));
    }
}
