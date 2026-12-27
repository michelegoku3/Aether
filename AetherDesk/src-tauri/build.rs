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

fn parse_css_import(line: &str) -> Option<&str> {
    let rest = line.trim().strip_prefix("@import")?.trim();
    let rest = rest.strip_suffix(';')?.trim();
    rest.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .or_else(|| rest.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
}

fn bundle_stylesheet(entry: &Path) -> String {
    println!("cargo:rerun-if-changed={}", entry.display());
    let source = std::fs::read_to_string(entry)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", entry.display()));
    let base_dir = entry
        .parent()
        .unwrap_or_else(|| panic!("{} has no parent directory", entry.display()));

    let mut chunks = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("@import") {
            continue;
        }
        let rel = parse_css_import(trimmed).unwrap_or_else(|| {
            panic!(
                "unsupported @import directive in {}: {trimmed}",
                entry.display()
            )
        });
        let partial_path = base_dir.join(rel);
        println!("cargo:rerun-if-changed={}", partial_path.display());
        let content = std::fs::read_to_string(&partial_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", partial_path.display()));
        chunks.push(content);
    }

    assert!(
        !chunks.is_empty(),
        "{} must import at least one stylesheet partial",
        entry.display()
    );
    let bundled = chunks.join("\n");
    assert!(
        !bundled.contains("@import"),
        "bundled stylesheet from {} still contains @import directives",
        entry.display()
    );
    bundled
}

fn main() {
    // The theme kit ships the exact stylesheet the app loads: `default.css` is
    // bundled at compile time from `src/style.css` and its ordered `@import`
    // partials, so it can never drift from the live app. A theme author (or an
    // AI) starts from that full class inventory instead of guessing.
    let out = std::path::PathBuf::from(
        std::env::var("OUT_DIR").expect("OUT_DIR is always set for build scripts"),
    )
    .join("default.css");
    let bundled = bundle_stylesheet(Path::new("../src/style.css"));
    std::fs::write(&out, bundled).expect("failed to write bundled default.css into OUT_DIR");

    load_local_oauth_env();

    tauri_build::build();
}
