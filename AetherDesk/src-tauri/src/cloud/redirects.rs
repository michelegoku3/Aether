//! Multi-PC path redirect builder for Ludusavi restore operations.
//!
//! When a backup was created on a machine with a different Windows user profile,
//! drive letter, Steam root, or Steam account ID, Ludusavi needs explicit
//! `redirects` in its `config.yaml` to map source paths to the local machine.

use crate::cloud::types::{LocalMachineContext, SaveMachineMeta};
use serde::{Deserialize, Serialize};

/// Ludusavi redirect kind (`restore` or `bidirectional`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RedirectKind {
    Restore,
    Bidirectional,
}

impl RedirectKind {
    pub fn as_yaml_str(self) -> &'static str {
        match self {
            Self::Restore => "restore",
            Self::Bidirectional => "bidirectional",
        }
    }
}

/// Single redirect entry written to `ludusavi/config.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LudusaviRedirect {
    pub kind: RedirectKind,
    pub source: String,
    pub target: String,
}

/// Normalizes a Windows/POSIX path for deterministic comparison and YAML output:
/// converts backslashes to forward slashes and strips trailing slashes (while
/// preserving a bare drive root like `C:/`).
pub fn normalize_path(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let mut out = trimmed.as_str();
    while out.len() > 3 && out.ends_with('/') {
        out = &out[..out.len() - 1];
    }
    if out.len() == 2 && out.as_bytes()[1] == b':' {
        return format!("{out}/");
    }
    out.to_string()
}

fn paths_equal(a: &str, b: &str) -> bool {
    normalize_path(a).eq_ignore_ascii_case(&normalize_path(b))
}

fn push_if_needed(
    redirects: &mut Vec<LudusaviRedirect>,
    kind: RedirectKind,
    source: &str,
    target: &str,
) {
    let src = normalize_path(source);
    let dst = normalize_path(target);
    if src.is_empty() || dst.is_empty() || paths_equal(&src, &dst) {
        return;
    }
    if redirects
        .iter()
        .any(|r| paths_equal(&r.source, &src) && paths_equal(&r.target, &dst))
    {
        return;
    }
    redirects.push(LudusaviRedirect {
        kind,
        source: src,
        target: dst,
    });
}

/// Builds the ordered list of Ludusavi redirects needed to restore a save from
/// `source` onto `local`.
///
/// More specific paths (such as `userdata/<account_id>`) are emitted before
/// broader roots (`steam_root`, `user_profile`) so prefix matching picks the
/// most specific rule first.
pub fn build_redirects(
    source: &SaveMachineMeta,
    local: &LocalMachineContext,
) -> Vec<LudusaviRedirect> {
    let mut redirects = Vec::new();

    if let (Some(src_acc), Some(dst_acc)) = (
        source.source_account_id.as_deref().map(str::trim),
        local.account_id.as_deref().map(str::trim),
    ) {
        if !src_acc.is_empty()
            && !dst_acc.is_empty()
            && !source.source_steam_root.trim().is_empty()
            && !local.steam_root.trim().is_empty()
        {
            let src_userdata = format!(
                "{}/userdata/{src_acc}",
                normalize_path(&source.source_steam_root)
            );
            let dst_userdata = format!("{}/userdata/{dst_acc}", normalize_path(&local.steam_root));
            push_if_needed(
                &mut redirects,
                RedirectKind::Restore,
                &src_userdata,
                &dst_userdata,
            );
        }
    }

    push_if_needed(
        &mut redirects,
        RedirectKind::Restore,
        &source.source_steam_root,
        &local.steam_root,
    );

    push_if_needed(
        &mut redirects,
        RedirectKind::Restore,
        &source.source_user_profile,
        &local.user_profile,
    );

    redirects
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(user: &str, steam: &str, account: Option<&str>) -> SaveMachineMeta {
        SaveMachineMeta {
            app_id: 620,
            ludusavi_game_name: Some("Portal 2".to_string()),
            source_user_profile: user.to_string(),
            source_steam_root: steam.to_string(),
            source_account_id: account.map(str::to_string),
            updated_at: 1_700_000_000,
            content_sha256: "abc".to_string(),
            machine_id: "pc-a".to_string(),
            save_source: crate::cloud::types::SavePathSource::Ludusavi,
            custom_save_paths: Vec::new(),
            machine_name: None,
            file_count: None,
            total_bytes: None,
            game_name: Some("Portal 2".to_string()),
            has_aether_artifacts: false,
            aether_sha256: None,
        }
    }

    #[test]
    fn same_pc_produces_zero_redirects() {
        let src = meta(
            r"C:\Users\Alice\",
            r"C:\Program Files (x86)\Steam\",
            Some("12345"),
        );
        let local = LocalMachineContext {
            user_profile: "c:/users/alice".to_string(),
            steam_root: "C:/Program Files (x86)/Steam".to_string(),
            account_id: Some("12345".to_string()),
        };

        assert!(build_redirects(&src, &local).is_empty());
    }

    #[test]
    fn different_username_creates_user_profile_redirect() {
        let src = meta(r"C:\Users\Alice", r"C:\Steam", Some("12345"));
        let local = LocalMachineContext {
            user_profile: r"C:\Users\Bob".to_string(),
            steam_root: r"C:\Steam".to_string(),
            account_id: Some("12345".to_string()),
        };

        let redirects = build_redirects(&src, &local);
        assert_eq!(redirects.len(), 1);
        assert_eq!(redirects[0].source, "C:/Users/Alice");
        assert_eq!(redirects[0].target, "C:/Users/Bob");
    }

    #[test]
    fn different_drive_and_steam_root_redirects_both() {
        let src = meta(r"C:\Users\Alice", r"D:\Games\Steam", None);
        let local = LocalMachineContext {
            user_profile: r"E:\Users\Alice".to_string(),
            steam_root: r"C:\Program Files (x86)\Steam".to_string(),
            account_id: None,
        };

        let redirects = build_redirects(&src, &local);
        assert_eq!(redirects.len(), 2);
        assert_eq!(redirects[0].source, "D:/Games/Steam");
        assert_eq!(redirects[0].target, "C:/Program Files (x86)/Steam");
        assert_eq!(redirects[1].source, "C:/Users/Alice");
        assert_eq!(redirects[1].target, "E:/Users/Alice");
    }

    #[test]
    fn different_account_id_places_userdata_redirect_before_steam_root() {
        let src = meta(r"C:\Users\Alice", r"D:\Steam", Some("11111"));
        let local = LocalMachineContext {
            user_profile: r"C:\Users\Alice".to_string(),
            steam_root: r"C:\Steam".to_string(),
            account_id: Some("22222".to_string()),
        };

        let redirects = build_redirects(&src, &local);
        assert_eq!(redirects.len(), 2);
        assert_eq!(redirects[0].source, "D:/Steam/userdata/11111");
        assert_eq!(redirects[0].target, "C:/Steam/userdata/22222");
        assert_eq!(redirects[1].source, "D:/Steam");
        assert_eq!(redirects[1].target, "C:/Steam");
    }
}
