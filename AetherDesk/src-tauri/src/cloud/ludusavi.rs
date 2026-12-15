//! Ludusavi CLI adapter and isolated `config.yaml` generator.
//!
//! Every invocation passes `--config <AetherData>/cloud/ludusavi` so AetherDesk
//! never reads or mutates a user's standalone Ludusavi installation.

use crate::cloud::redirects::{normalize_path, LudusaviRedirect};
use crate::cloud::runner::ProcessRunner;
use crate::cloud::types::CloudError;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Backup storage format written into `ludusavi/config.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LudusaviBackupFormat {
    Simple,
    Zip,
}

impl LudusaviBackupFormat {
    pub fn as_yaml_str(self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::Zip => "zip",
        }
    }
}

/// Custom game definition rendered under `customGames:` in `ludusavi/config.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LudusaviCustomGame {
    pub name: String,
    pub files: Vec<String>,
}

/// Configuration rendered to `<AetherData>/cloud/ludusavi/config.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LudusaviConfig {
    pub backup_path: PathBuf,
    pub format: LudusaviBackupFormat,
    pub redirects: Vec<LudusaviRedirect>,
    pub steam_root: Option<PathBuf>,
    pub custom_games: Vec<LudusaviCustomGame>,
}

/// Escapes a string as a YAML double-quoted scalar.
fn yaml_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Renders a minimal, deterministic Ludusavi `config.yaml`.
pub fn render_config_yaml(cfg: &LudusaviConfig) -> String {
    let backup_path = normalize_path(&cfg.backup_path.to_string_lossy());
    let mut yaml = String::new();
    yaml.push_str("manifest:\n");
    yaml.push_str("  enable: true\n");
    let steam_entry = cfg
        .steam_root
        .as_ref()
        .map(|p| normalize_path(&p.to_string_lossy()))
        .filter(|s| !s.is_empty());
    if let Some(steam) = steam_entry {
        yaml.push_str("roots:\n");
        yaml.push_str(&format!("  - path: {}\n", yaml_quote(&steam)));
        yaml.push_str("    store: steam\n");
    } else {
        yaml.push_str("roots: []\n");
    }
    if cfg.redirects.is_empty() {
        yaml.push_str("redirects: []\n");
    } else {
        yaml.push_str("redirects:\n");
        for r in &cfg.redirects {
            yaml.push_str(&format!("  - kind: {}\n", r.kind.as_yaml_str()));
            yaml.push_str(&format!("    source: {}\n", yaml_quote(&r.source)));
            yaml.push_str(&format!("    target: {}\n", yaml_quote(&r.target)));
        }
    }
    yaml.push_str("backup:\n");
    yaml.push_str(&format!("  path: {}\n", yaml_quote(&backup_path)));
    yaml.push_str("  format:\n");
    yaml.push_str(&format!("    chosen: {}\n", cfg.format.as_yaml_str()));
    yaml.push_str("restore:\n");
    yaml.push_str(&format!("  path: {}\n", yaml_quote(&backup_path)));
    if !cfg.custom_games.is_empty() {
        yaml.push_str("customGames:\n");
        for game in &cfg.custom_games {
            yaml.push_str(&format!("  - name: {}\n", yaml_quote(&game.name)));
            yaml.push_str("    integration: override\n");
            if game.files.is_empty() {
                yaml.push_str("    files: []\n");
            } else {
                yaml.push_str("    files:\n");
                for file in &game.files {
                    let norm = normalize_path(file);
                    if !norm.is_empty() {
                        yaml.push_str(&format!("      - {}\n", yaml_quote(&norm)));
                    }
                }
            }
            yaml.push_str("    registry: []\n");
            yaml.push_str("    installDir: []\n");
            yaml.push_str("    winePrefix: []\n");
        }
    }
    yaml
}

/// Writes `config.yaml` into `config_dir`, creating parent directories as needed.
pub fn write_config_yaml(config_dir: &Path, cfg: &LudusaviConfig) -> Result<PathBuf, CloudError> {
    fs::create_dir_all(config_dir)
        .map_err(|e| CloudError::Io(format!("create {}: {e}", config_dir.display())))?;
    let path = config_dir.join("config.yaml");
    let content = render_config_yaml(cfg);
    crate::core::state_io::write_atomic(&path, content.as_bytes())
        .map_err(|e| CloudError::Io(format!("write {}: {e}", path.display())))?;
    Ok(path)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LudusaviErrors {
    #[serde(default)]
    pub some_games_failed: bool,
    #[serde(default)]
    pub unknown_games: Vec<String>,
    #[serde(default)]
    pub cloud_conflict: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LudusaviOverall {
    #[serde(default)]
    pub total_games: u64,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub processed_games: u64,
    #[serde(default)]
    pub processed_bytes: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LudusaviGameEntry {
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub files: HashMap<String, serde_json::Value>,
    #[serde(default)]
    pub registry: HashMap<String, serde_json::Value>,
}

/// Parsed JSON payload from `ludusavi --api` commands.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LudusaviApiResponse {
    #[serde(default)]
    pub errors: LudusaviErrors,
    #[serde(default)]
    pub overall: LudusaviOverall,
    #[serde(default)]
    pub games: HashMap<String, LudusaviGameEntry>,
}

/// Returns true only when Ludusavi actually processed at least one game.
pub fn ludusavi_restore_succeeded(resp: &LudusaviApiResponse) -> bool {
    resp.overall.processed_games > 0
}

/// Extracts `(decision, file_count)` for `game_name` (or the first reported game)
/// from a Ludusavi API response for diagnostic logging.
pub fn summarize_game_entry(resp: &LudusaviApiResponse, game_name: &str) -> (String, usize) {
    let entry = resp
        .games
        .get(game_name)
        .or_else(|| resp.games.values().next());
    match entry {
        Some(game) => (
            game.decision
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
            game.files.len(),
        ),
        None => ("none".to_string(), 0),
    }
}

/// Adapter around `ludusavi.exe`.
pub struct LudusaviAdapter<R: ProcessRunner> {
    exe_path: PathBuf,
    config_dir: PathBuf,
    runner: R,
    skip_manifest_update: bool,
}

impl<R: ProcessRunner> LudusaviAdapter<R> {
    pub fn new(exe_path: PathBuf, config_dir: PathBuf, runner: R) -> Self {
        Self {
            exe_path,
            config_dir,
            runner,
            skip_manifest_update: false,
        }
    }

    /// Configures whether `--no-manifest-update` is passed to Ludusavi.
    pub fn with_skip_manifest_update(mut self, skip: bool) -> Self {
        self.skip_manifest_update = skip;
        self
    }

    /// Updates whether subsequent Ludusavi invocations pass `--no-manifest-update`.
    pub fn set_skip_manifest_update(&mut self, skip: bool) {
        self.skip_manifest_update = skip;
    }

    fn base_args(&self) -> Vec<String> {
        let mut args = vec![
            "--config".to_string(),
            self.config_dir.to_string_lossy().into_owned(),
        ];
        if self.skip_manifest_update {
            args.push("--no-manifest-update".to_string());
        }
        args
    }

    fn run_api(
        &self,
        sub_args: &[String],
        allow_unknown_games: bool,
    ) -> Result<LudusaviApiResponse, CloudError> {
        let mut args = self.base_args();
        args.extend(sub_args.iter().cloned());

        let output = self
            .runner
            .run(&self.exe_path, &args, None)
            .map_err(|detail| CloudError::ProcessFailed {
                tool: "ludusavi".to_string(),
                detail,
            })?;

        let trimmed = output.stdout.trim();
        if trimmed.is_empty() {
            let detail = if output.stderr.trim().is_empty() {
                format!(
                    "ludusavi returned empty output (exit {:?})",
                    output.status_code
                )
            } else {
                output.stderr.trim().to_string()
            };
            return Err(CloudError::ProcessFailed {
                tool: "ludusavi".to_string(),
                detail,
            });
        }

        let parsed: LudusaviApiResponse = serde_json::from_str(trimmed).map_err(|e| {
            let stderr_note = if output.stderr.trim().is_empty() {
                String::new()
            } else {
                format!(" (stderr: {})", output.stderr.trim())
            };
            CloudError::InvalidData(format!("ludusavi JSON parse failed: {e}{stderr_note}"))
        })?;

        if parsed.errors.some_games_failed {
            let detail = if output.stderr.trim().is_empty() {
                "Ludusavi reported failed game operations.".to_string()
            } else {
                output.stderr.trim().to_string()
            };
            return Err(CloudError::ProcessFailed {
                tool: "ludusavi".to_string(),
                detail,
            });
        }

        if !output.success() {
            // `ludusavi find --api --steam-id <id>` exits with status 1 and
            // populates `errors.unknownGames` when the Steam AppID is not
            // present in Ludusavi's manifest. Treat that as a clean miss so
            // callers can still sync Aether artifacts.
            if allow_unknown_games
                && parsed.games.is_empty()
                && !parsed.errors.unknown_games.is_empty()
            {
                return Ok(parsed);
            }
            let detail = if output.stderr.trim().is_empty() {
                format!("ludusavi exited with status {:?}", output.status_code)
            } else {
                output.stderr.trim().to_string()
            };
            return Err(CloudError::ProcessFailed {
                tool: "ludusavi".to_string(),
                detail,
            });
        }

        Ok(parsed)
    }

    /// Resolves the canonical Ludusavi game title for a Steam AppID.
    pub fn find_by_steam_id(&self, app_id: u32) -> Result<Option<String>, CloudError> {
        let args = vec![
            "find".to_string(),
            "--api".to_string(),
            "--steam-id".to_string(),
            app_id.to_string(),
        ];
        let resp = self.run_api(&args, true)?;
        let mut names: Vec<String> = resp.games.into_keys().collect();
        names.sort();
        Ok(names.into_iter().next())
    }

    /// Runs `ludusavi backup --api [--preview] --force <game_name>`.
    pub fn backup(
        &self,
        game_name: &str,
        preview: bool,
    ) -> Result<LudusaviApiResponse, CloudError> {
        let mut args = vec!["backup".to_string(), "--api".to_string()];
        if preview {
            args.push("--preview".to_string());
        } else {
            args.push("--force".to_string());
        }
        args.push(game_name.to_string());
        self.run_api(&args, false)
    }

    /// Runs `ludusavi restore --api [--preview] --force <game_name>`.
    pub fn restore(
        &self,
        game_name: &str,
        preview: bool,
    ) -> Result<LudusaviApiResponse, CloudError> {
        let mut args = vec!["restore".to_string(), "--api".to_string()];
        if preview {
            args.push("--preview".to_string());
        } else {
            args.push("--force".to_string());
        }
        args.push(game_name.to_string());
        self.run_api(&args, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::redirects::RedirectKind;
    use crate::cloud::runner::ProcessOutput;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    #[derive(Clone)]
    struct MockRunner {
        captured_args: Arc<Mutex<Vec<Vec<String>>>>,
        response: ProcessOutput,
    }

    impl MockRunner {
        fn new(response: ProcessOutput) -> Self {
            Self {
                captured_args: Arc::new(Mutex::new(Vec::new())),
                response,
            }
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.captured_args.lock().unwrap().clone()
        }
    }

    impl ProcessRunner for MockRunner {
        fn run(
            &self,
            _program: &Path,
            args: &[String],
            _cwd: Option<&Path>,
        ) -> Result<ProcessOutput, String> {
            self.captured_args.lock().unwrap().push(args.to_vec());
            Ok(self.response.clone())
        }
    }

    #[test]
    fn find_by_steam_id_passes_isolated_config_and_parses_game_name() {
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: r#"{"errors":{},"overall":{"totalGames":1},"games":{"Portal 2":{"decision":"Processed"}}}"#.to_string(),
            stderr: String::new(),
        });
        let adapter = LudusaviAdapter::new(
            PathBuf::from("ludusavi.exe"),
            PathBuf::from("C:/Aether/AetherData/cloud/ludusavi"),
            runner.clone(),
        );

        let found = adapter.find_by_steam_id(620).unwrap();
        assert_eq!(found.as_deref(), Some("Portal 2"));

        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0][0], "--config");
        assert_eq!(calls[0][1], "C:/Aether/AetherData/cloud/ludusavi");
        assert!(calls[0].contains(&"--steam-id".to_string()));
        assert!(calls[0].contains(&"620".to_string()));
    }

    #[test]
    fn find_by_steam_id_returns_none_when_game_not_found() {
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: r#"{"errors":{},"overall":{"totalGames":0},"games":{}}"#.to_string(),
            stderr: String::new(),
        });
        let adapter =
            LudusaviAdapter::new(PathBuf::from("ludusavi.exe"), PathBuf::from("cfg"), runner);

        assert_eq!(adapter.find_by_steam_id(999_999).unwrap(), None);
    }

    #[test]
    fn find_by_steam_id_returns_none_when_ludusavi_reports_unknown_game_with_exit_1() {
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(1),
            stdout: r#"{"errors":{"unknownGames":["431960"]},"games":{}}"#.to_string(),
            stderr: "No info for these games:\n  - 431960".to_string(),
        });
        let adapter =
            LudusaviAdapter::new(PathBuf::from("ludusavi.exe"), PathBuf::from("cfg"), runner);

        assert_eq!(adapter.find_by_steam_id(431_960).unwrap(), None);
    }

    #[test]
    fn skip_manifest_update_passes_global_flag_before_subcommand() {
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: r#"{"errors":{},"overall":{"totalGames":1},"games":{"Portal 2":{"decision":"Processed"}}}"#.to_string(),
            stderr: String::new(),
        });
        let adapter = LudusaviAdapter::new(
            PathBuf::from("ludusavi.exe"),
            PathBuf::from("cfg"),
            runner.clone(),
        )
        .with_skip_manifest_update(true);

        let _ = adapter.find_by_steam_id(620).unwrap();
        let calls = runner.calls();
        assert_eq!(calls[0][0], "--config");
        assert_eq!(calls[0][1], "cfg");
        assert_eq!(calls[0][2], "--no-manifest-update");
        assert_eq!(calls[0][3], "find");
    }

    #[test]
    fn backup_returns_error_when_some_games_failed() {
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(0),
            stdout: r#"{"errors":{"someGamesFailed":true},"overall":{"totalGames":1},"games":{}}"#
                .to_string(),
            stderr: "permission denied".to_string(),
        });
        let adapter =
            LudusaviAdapter::new(PathBuf::from("ludusavi.exe"), PathBuf::from("cfg"), runner);

        let err = adapter.backup("Portal 2", false).unwrap_err();
        assert!(matches!(err, CloudError::ProcessFailed { .. }));
        assert!(err.to_string().contains("permission denied"));
    }

    #[test]
    fn restore_reports_nonzero_exit_and_non_json_stderr() {
        let runner = MockRunner::new(ProcessOutput {
            status_code: Some(1),
            stdout: String::new(),
            stderr: "fatal: invalid config".to_string(),
        });
        let adapter =
            LudusaviAdapter::new(PathBuf::from("ludusavi.exe"), PathBuf::from("cfg"), runner);

        let err = adapter.restore("Portal 2", false).unwrap_err();
        assert!(matches!(err, CloudError::ProcessFailed { .. }));
        assert!(err.to_string().contains("invalid config"));
    }

    #[test]
    fn write_config_yaml_serializes_backup_path_and_redirects() {
        let tmp = TempDir::new().unwrap();
        let cfg = LudusaviConfig {
            backup_path: PathBuf::from(r"C:\Aether\AetherData\cloud\staging\saves"),
            format: LudusaviBackupFormat::Zip,
            redirects: vec![LudusaviRedirect {
                kind: RedirectKind::Restore,
                source: "C:/Users/Alice".to_string(),
                target: "C:/Users/Bob".to_string(),
            }],
            steam_root: Some(PathBuf::from(r"C:\Program Files (x86)\Steam")),
            custom_games: Vec::new(),
        };

        let path = write_config_yaml(tmp.path(), &cfg).unwrap();
        let raw = fs::read_to_string(path).unwrap();
        assert!(raw.contains(r#"path: "C:/Aether/AetherData/cloud/staging/saves""#));
        assert!(raw.contains("chosen: zip"));
        assert!(raw.contains(r#"source: "C:/Users/Alice""#));
        assert!(raw.contains(r#"target: "C:/Users/Bob""#));
        assert!(raw.contains(r#"path: "C:/Program Files (x86)/Steam""#));
    }

    #[test]
    fn render_config_yaml_emits_empty_sequences_for_missing_roots_and_redirects() {
        let cfg = LudusaviConfig {
            backup_path: PathBuf::from(r"C:\Aether\saves"),
            format: LudusaviBackupFormat::Zip,
            redirects: Vec::new(),
            steam_root: None,
            custom_games: Vec::new(),
        };
        let raw = render_config_yaml(&cfg);
        assert!(raw.contains("roots: []\n"));
        assert!(raw.contains("redirects: []\n"));
        assert!(!raw.contains("redirects:\n"));
        assert!(!raw.contains("customGames:"));
    }

    #[test]
    fn render_config_yaml_serializes_custom_games_with_override_schema() {
        let cfg = LudusaviConfig {
            backup_path: PathBuf::from(r"C:\Aether\saves"),
            format: LudusaviBackupFormat::Zip,
            redirects: Vec::new(),
            steam_root: None,
            custom_games: vec![LudusaviCustomGame {
                name: "AetherApp_3618390".to_string(),
                files: vec![r"C:\Users\Alice\AppData\LocalLow\Studio\Gamblers Table".to_string()],
            }],
        };
        let raw = render_config_yaml(&cfg);
        assert!(raw.contains("customGames:\n"));
        assert!(raw.contains("  - name: \"AetherApp_3618390\"\n"));
        assert!(raw.contains("    integration: override\n"));
        assert!(raw.contains("      - \"C:/Users/Alice/AppData/LocalLow/Studio/Gamblers Table\"\n"));
        assert!(raw.contains("    registry: []\n"));
        assert!(raw.contains("    installDir: []\n"));
        assert!(raw.contains("    winePrefix: []\n"));
    }
}
