//! Thin policy adapter for `[cloud] auto_sync_on_exit` in `aethercore.toml`.
//!
//! Shared document editing and locking live in `core::config_document`.

use std::path::Path;

#[allow(dead_code)]
pub fn read_auto_sync_on_exit(path: &Path) -> Option<bool> {
    let doc = super::config_document::read(path)?;
    doc.get("cloud")?.get("auto_sync_on_exit")?.as_bool()
}

pub fn set_auto_sync_on_exit_in_toml(path: &Path, enabled: bool) -> Result<bool, String> {
    super::config_document::set_value(
        path,
        "cloud",
        "auto_sync_on_exit",
        toml_edit::Value::from(enabled),
    )
}

/// Synchronizes `[cloud] auto_sync_on_exit` into `<steam_root>/aethercore/aethercore.toml`
/// when AetherCore is installed in that Steam directory.
#[allow(dead_code)]
pub fn sync_auto_sync_config_for_steam(steam_root: &Path, enabled: bool) -> Result<bool, String> {
    let aethercore_dir = steam_root.join("aethercore");
    if !aethercore_dir.is_dir() {
        return Ok(false);
    }
    let toml_path = aethercore_dir.join("aethercore.toml");
    set_auto_sync_on_exit_in_toml(&toml_path, enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_tmp(content: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().expect("tmp file");
        f.write_all(content.as_bytes()).expect("write tmp");
        f
    }

    #[test]
    fn read_missing_cloud_key_returns_none() {
        let f = write_tmp("[log]\nlevel = \"info\"\n");
        assert_eq!(read_auto_sync_on_exit(f.path()), None);
    }

    #[test]
    fn set_creates_cloud_section_and_preserves_existing_comments_and_sections() {
        let f = write_tmp(
            "# top comment\n[log]\nlevel = \"info\"  # keep inline\n\n[presence]\ndefault_mode = \"showonline\"\n",
        );
        assert!(set_auto_sync_on_exit_in_toml(f.path(), true).unwrap());
        let content = std::fs::read_to_string(f.path()).unwrap();
        assert!(content.contains("# top comment"));
        assert!(content.contains("# keep inline"));
        assert!(content.contains("default_mode = \"showonline\""));
        assert!(content.contains("[cloud]"));
        assert!(content.contains("auto_sync_on_exit = true"));
        assert_eq!(read_auto_sync_on_exit(f.path()), Some(true));

        // Idempotent when value is unchanged
        assert!(!set_auto_sync_on_exit_in_toml(f.path(), true).unwrap());

        // Flips cleanly to false
        assert!(set_auto_sync_on_exit_in_toml(f.path(), false).unwrap());
        assert_eq!(read_auto_sync_on_exit(f.path()), Some(false));
    }
}
