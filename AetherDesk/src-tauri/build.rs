use std::collections::HashMap;
use std::path::Path;

const GDRIVE_ENV_KEYS: [&str; 2] = ["AETHER_GDRIVE_CLIENT_ID", "AETHER_GDRIVE_CLIENT_SECRET"];

fn parse_dotenv(path: &Path) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    let Ok(contents) = std::fs::read_to_string(path) else {
        return vars;
    };
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim);
        let Some((key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = raw_val.trim();
        let val = val
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| val.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(val)
            .trim();
        if !key.is_empty() && !val.is_empty() {
            vars.insert(key.to_string(), val.to_string());
        }
    }
    vars
}

fn load_local_oauth_env() {
    // Watch both process env vars and optional gitignored local `.env` files so
    // `option_env!` in `cloud/rclone.rs` picks up local builds automatically
    // while keeping CI/shell environment variables as the highest priority.
    for key in GDRIVE_ENV_KEYS {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let candidate_paths = [Path::new("../.env"), Path::new("../../.env")];
    for path in candidate_paths {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let mut fallback = HashMap::new();
    // Load repo-root `.env` first, then allow `AetherDesk/.env` to override it.
    for path in candidate_paths.into_iter().rev() {
        fallback.extend(parse_dotenv(path));
    }

    for key in GDRIVE_ENV_KEYS {
        let env_set = std::env::var(key)
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        if !env_set {
            if let Some(val) = fallback.get(key) {
                println!("cargo:rustc-env={key}={val}");
            }
        }
    }
}

fn main() {
    // The theme kit ships the exact stylesheet the app loads: `default.css` is
    // copied at compile time and embedded, so it can never drift from
    // `src/style.css`. A theme author (or an AI) starts from that full class
    // inventory instead of guessing.
    println!("cargo:rerun-if-changed=../src/style.css");
    let out = std::path::PathBuf::from(
        std::env::var("OUT_DIR").expect("OUT_DIR is always set for build scripts"),
    )
    .join("default.css");
    std::fs::copy("../src/style.css", &out)
        .expect("failed to copy AetherDesk/src/style.css into OUT_DIR");

    load_local_oauth_env();

    tauri_build::build();
}
