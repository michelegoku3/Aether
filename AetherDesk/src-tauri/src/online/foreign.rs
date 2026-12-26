//! Classification of **foreign** cracks and UCO2 files already on disk.
//!
//! This is NOT AetherOnline (the Aether payload, `-aetheronline` token): only
//! THIRD-PARTY OFME (online-fix.me) and UCO2 files are detected here. The single
//! place that decides "these files are OFME / UCO2": detection, enable_online,
//! set_aether_* and the UI all read from here. Scanning is recursive: Bodycam and
//! Unreal titles keep markers in `Binaries/Win64`, not next to `steam_api`.

use crate::online::types::Conflict;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// File names that alone identify an online-fix.me / SteamFix pack.
const OFME_STRONG: &[&str] = &[
    "onlinefix64.dll",
    "onlinefix.dll",
    "onlinefix.ini",
    "onlinefix.json",
    "steamfix64.dll",
    "steamfix.dll",
    "steamfix.ini",
];

const OFME_SUPPORT: &[&str] = &[
    "onlinefix.url",
    "dlllist.txt",
    "steamoverlay64.dll",
    "stubdrm64.dll",
    "photonbridge.dll",
];

/// Stem prefixes of known OFME `.of` + `.dll` companion wrappers (e.g.
/// `EOSSDK-Win64-Shipping.of` paired with `EOSSDK-Win64-Shipping.dll`).
/// These are distinctive enough to classify as OFME even if root markers
/// were already removed by an earlier partial cleanup.
const KNOWN_OF_WRAPPER_PREFIXES: &[&str] = &["eossdk-", "steam_api"];

/// UCO2 markers (not OFME). `union-crax.ini` is the signature; plugins/proxies
/// carry UCOnline2 release proper names.
const UCO2_MARKERS: &[&str] = &[
    "union-crax.ini",
    "overlay_proxy.dll",
    "photon_universal.dll",
    "eos_custom.dll",
    "playfab_universal.dll",
    "coherence_universal.dll",
];

/// Unreal/asset folders to skip while scanning: no cracks there, and Bodycam
/// holds tens of GB in `Content/`.
const SKIP_DIRS: &[&str] = &[
    "content",
    "intermediate",
    "saved",
    "deriveddatacache",
    ".git",
    ".svn",
    "__pycache__",
    "node_modules",
];

/// Outcome serialized to the UI (camelCase).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForeignOnlineReport {
    /// online-fix.me / SteamFix pack on disk (even nested).
    pub ofme: bool,
    /// UCOnline2 files already present (even with no Aether record).
    pub uco2: bool,
    /// OFME paths that triggered the verdict (for messages).
    pub files: Vec<PathBuf>,
    /// Detected UCO2 file paths (for the journal-less cleanup path).
    #[serde(default)]
    pub uco2_files: Vec<PathBuf>,
}

impl ForeignOnlineReport {
    pub fn from_conflicts(conflicts: &[Conflict]) -> Self {
        let files = ofme_files(conflicts);
        Self {
            ofme: !files.is_empty(),
            uco2: false,
            files,
            uco2_files: Vec::new(),
        }
    }

    pub fn refuse_uco2(&self) -> String {
        format!(
            "online-fix.me files are in this folder ({}). Remove them before enabling UCO2 — the two Spacewar stacks cannot share a process.",
            display_files(&self.files)
        )
    }

    pub fn refuse_online_aether(&self) -> String {
        format!(
            "online-fix.me files are in this folder ({}). Online Aether is Aether's own payload, not that crack. Keep None to use the crack, or remove the files to use Online Aether.",
            display_files(&self.files)
        )
    }

    pub fn refuse_showonline(&self) -> String {
        format!(
            "This folder already spoofs Spacewar via online-fix.me ({}). Show Online would remap presence again and break invites. Keep None.",
            display_files(&self.files)
        )
    }

    pub fn refuse_showonline_uco2(&self) -> String {
        "UCO2 files are already in this folder. Show Online remaps Spacewar and breaks invites. Keep None.".to_string()
    }

    pub fn refuse_online_aether_uco2(&self) -> String {
        "UCO2 files are already in this folder. Online Aether and UCO2 cannot share a process."
            .to_string()
    }
}

/// Family stems: any file name containing one (already lowercased) belongs
/// to an online-fix.me / SteamFix pack, including variant spellings the
/// exact lists above never heard of. Legit games do not ship such names,
/// so this is a strong signal, not a guess.
fn has_ofme_stem(lower: &str) -> bool {
    lower.contains("onlinefix") || lower.contains("steamfix")
}

fn is_known_of_wrapper_stem(stem_lower: &str) -> bool {
    KNOWN_OF_WRAPPER_PREFIXES
        .iter()
        .any(|prefix| stem_lower.starts_with(prefix))
}

/// Engine-independent recursive scan: works even when `GameInspector`
/// does not recognize the game.
pub fn scan(root: &Path) -> ForeignOnlineReport {
    let walked = walk_marker_files(root);
    let mut by_dir_and_name: HashMap<(PathBuf, String), PathBuf> =
        HashMap::with_capacity(walked.len());
    for path in &walked {
        if let (Some(parent), Some(lower)) = (path.parent(), file_name_lower(path)) {
            by_dir_and_name.insert((parent.to_path_buf(), lower), path.clone());
        }
    }

    let mut ofme = Vec::new();
    let mut uco2 = Vec::new();

    for path in &walked {
        let Some(lower) = file_name_lower(path) else {
            continue;
        };
        if UCO2_MARKERS.iter().any(|n| *n == lower) {
            uco2.push(path.clone());
            continue;
        }
        if OFME_STRONG.iter().any(|n| *n == lower)
            || OFME_SUPPORT.iter().any(|n| *n == lower)
            || has_ofme_stem(&lower)
        {
            ofme.push(path.clone());
            continue;
        }
        if is_winmm_name(&lower) && ofme_sibling(path) {
            ofme.push(path.clone());
        }
    }

    // Pass 2: OFME `.of` + `.dll` companion wrappers (e.g. EOS/Steamworks
    // proxy pairs in nested `Plugins/x86_64/` folders). Any `<stem>.of` +
    // `<stem>.dll` pair counts when an OFME pack is already present in the
    // tree; known EOS/Steam wrapper stems count even on their own.
    let has_pack_marker = !ofme.is_empty();
    for path in &walked {
        let (Some(parent), Some(lower)) = (path.parent(), file_name_lower(path)) else {
            continue;
        };
        let Some(stem) = lower.strip_suffix(".of") else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
        if !has_pack_marker && !is_known_of_wrapper_stem(stem) {
            continue;
        }
        let sibling_key = (parent.to_path_buf(), format!("{stem}.dll"));
        if let Some(dll_path) = by_dir_and_name.get(&sibling_key) {
            ofme.push(path.clone());
            ofme.push(dll_path.clone());
        }
    }

    ofme.sort();
    ofme.dedup();
    uco2.sort();
    uco2.dedup();

    ForeignOnlineReport {
        ofme: !ofme.is_empty(),
        uco2: !uco2.is_empty(),
        files: ofme,
        uco2_files: uco2,
    }
}

/// Conflict to quarantine for an already-classified OFME file.
pub fn conflict_for_ofme_file(path: &Path) -> Conflict {
    let lower = file_name_lower(path).unwrap_or_default();
    match lower.as_str() {
        "steamfix64.dll" | "steamfix.dll" | "steamfix.ini" => {
            Conflict::SteamFix(path.to_path_buf())
        }
        "onlinefix64.dll" | "onlinefix.dll" => Conflict::Ofme(path.to_path_buf()),
        _ => Conflict::NamedFixFile(path.to_path_buf()),
    }
}

/// OFME/SteamFix files from an already-computed conflict list.
pub fn ofme_files(conflicts: &[Conflict]) -> Vec<PathBuf> {
    conflicts
        .iter()
        .filter_map(|conflict| match conflict {
            Conflict::Ofme(path) | Conflict::SteamFix(path) => Some(path.clone()),
            Conflict::NamedFixFile(path) if named_is_ofme(path) => Some(path.clone()),
            _ => None,
        })
        .collect()
}

pub fn has_ofme(conflicts: &[Conflict]) -> bool {
    !ofme_files(conflicts).is_empty()
}

/// True when a lowercased filename is unmistakably a foreign crack/online-fix
/// marker that no clean Steam game ships (OFME strong/support/stem or UCO2).
pub(crate) fn is_foreign_crack_only_name(lower: &str) -> bool {
    OFME_STRONG.iter().any(|n| *n == lower)
        || OFME_SUPPORT.iter().any(|n| *n == lower)
        || has_ofme_stem(lower)
        || UCO2_MARKERS.iter().any(|n| *n == lower)
}

pub(crate) fn is_winmm_proxy_name(lower: &str) -> bool {
    is_winmm_name(lower)
}

pub(crate) fn is_known_of_wrapper_stem_name(stem_lower: &str) -> bool {
    is_known_of_wrapper_stem(stem_lower)
}

pub(crate) fn named_is_ofme(path: &Path) -> bool {
    let Some(lower) = file_name_lower(path) else {
        return false;
    };
    if OFME_STRONG.iter().any(|n| *n == lower)
        || OFME_SUPPORT.iter().any(|n| *n == lower)
        || has_ofme_stem(&lower)
    {
        return true;
    }
    if is_winmm_name(&lower) && ofme_sibling(path) {
        return true;
    }
    is_known_of_wrapper_pair(path, &lower)
}

fn is_known_of_wrapper_pair(path: &Path, lower: &str) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    if let Some(stem) = lower.strip_suffix(".of") {
        return is_known_of_wrapper_stem(stem) && has_sibling_ci(dir, &format!("{stem}.dll"));
    }
    if let Some(stem) = lower.strip_suffix(".dll") {
        return is_known_of_wrapper_stem(stem) && has_sibling_ci(dir, &format!("{stem}.of"));
    }
    false
}

fn has_sibling_ci(dir: &Path, target_lower: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.to_ascii_lowercase() == target_lower)
    })
}

fn is_winmm_name(lower: &str) -> bool {
    lower == "winmm.dll" || lower == "winmm.ini" || lower == "winmm.txt"
}

fn ofme_sibling(path: &Path) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    OFME_STRONG
        .iter()
        .chain(OFME_SUPPORT.iter())
        .any(|name| dir.join(name).is_file())
}

fn file_name_lower(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase())
}

fn walk_marker_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                let skip = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| SKIP_DIRS.iter().any(|s| n.eq_ignore_ascii_case(s)))
                    .unwrap_or(false);
                if !skip {
                    stack.push(path);
                }
            } else if kind.is_file() {
                out.push(path);
            }
        }
    }
    out
}

fn display_files(files: &[PathBuf]) -> String {
    files
        .iter()
        .filter_map(|p| p.file_name()?.to_str())
        .collect::<Vec<_>>()
        .join(", ")
}
