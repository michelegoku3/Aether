//! Game installation inspection.
//!
//! Rust port of the UCOnline2 `patch.bat` detection rules.
//! Every function is pure (input: path; output: data) and does not depend on
//! Tauri: readable, testable with `tempdir` fixtures, reusable from any front-end.
//!
//! The rules preserve the bug cases already fixed by UCOnline2:
//!   * `*_Data` alone is not enough (Farming Simulator has `web_data`) — the
//!     `Managed\` or `il2cpp_data\` marker is required;
//!   * the Steamworks DLL may exist in several places (Farming Simulator has
//!     one copy in root and one in `x64\`) — the one next to the biggest exe
//!     wins, not the first match;
//!   * the ini goes next to the RUNNING EXE, not in the root
//!     (for Unreal the root is never read).

use crate::external_tools::constants::{
    is_steamless_backup_name, is_steamless_unpacked_name, UCO_PROXY_MAX_BYTES,
};
use crate::external_tools::fs::{contains_bytes, read_for_scan, walk_dirs, walk_files};
use crate::online::steamstub::detect_steamstub;
use crate::online::types::{
    BackendReport, Conflict, DetectionReport, Engine, GameArch, PhotonFlavor,
};
use std::fs;
use std::path::{Path, PathBuf};

/// File name of the early overlay proxy by engine (x64 only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayTarget {
    pub file_name: &'static str,
    pub path: PathBuf,
    /// True when the proxy name is confirmed by engine rules (Unity/Unreal) or
    /// the executable's PE import table; false when Generic fell back to
    /// `version.dll` because imports were hidden or packed.
    pub inferred: bool,
}

/// Why the game inspection failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectionError {
    /// No known marker (Unity / Unreal / steam_api64.dll).
    UnrecognizedGame(String),
}

impl std::fmt::Display for DetectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DetectionError::UnrecognizedGame(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for DetectionError {}

/// File/string names used as markers (mirrors patch.bat).
const STEAM_API64_DLL: &str = "steam_api64.dll";
const STEAM_API_DLL: &str = "steam_api.dll";
const UNITY_DATA_SUFFIX: &str = "_Data";
const UNREAL_SHIPPING_SUFFIX: &str = "-win64-shipping.exe";
const UNREAL_SKIP_SUBSTR: &str = "crashreport";
const COLD_CLIENT_INI: &str = "steamclient64.ini";
const COHERENCE_SCHEMA: &str = "combined.schema";
const EOS_DLL_SHIPPING: &str = "EOSSDK-Win64-Shipping.dll";
const EOS_DLL: &str = "EOSSDK.dll";

/// Generic proxy DLLs that a fix may hide behind (only when small).
/// `version.dll`, `winmm.dll`, and legacy `XINPUT1_3.dll` are NOT here:
/// `version.dll`/`winmm.dll` are UCO2 overlay proxy names and the deployer
/// manages them (while OFME-paired `winmm.dll` is caught by `foreign::scan`).
const PROXY_DLLS: &[&str] = &["dxgi.dll", "dsound.dll", "winhttp.dll"];

/// Names reserved for the early overlay proxy (never treated as generic ProxyDll conflicts).
const OVERLAY_PROXY_NAMES: &[&str] = &["version.dll", "winmm.dll", "xinput1_3.dll"];

/// ANSI strings in IL2CPP metadata / in Unreal exes.
const STR_FUSION: &[u8] = b"NetworkRunner";
const STR_LOAD_BALANCING: &[u8] = b"LoadBalancingClient";
const STR_PHOTON_NETWORK: &[u8] = b"PhotonNetwork";
const STR_PHOTON_VOICE: &[u8] = b"PhotonVoice";
const STR_BOLT_RUNTIME_SETTINGS: &[u8] = b"BoltRuntimeSettings";
const STR_PHOTON_BOLT: &[u8] = b"Photon.Bolt";
const STR_PLAYFAB_SETTINGS: &[u8] = b"PlayFabSettings";
const STR_PLAYFAB_CLIENT_API: &[u8] = b"PlayFabClientAPI";
const STR_COHERENCE_BRIDGE: &[u8] = b"CoherenceBridge";
const STR_EOS_SUBSYSTEM: &[u8] = b"OnlineSubsystemEOS";
const STR_PLAYFAB_SUBSYSTEM: &[u8] = b"OnlineSubsystemPlayFab";
const STR_PHOTON_UNITY_NETWORKING: &[u8] = b"PhotonUnityNetworking";

/// Inspect the game installation in `root` and produce the full
/// fact report needed to deploy UCOnline2.
pub struct GameInspector;

impl GameInspector {
    pub fn inspect(root: &Path) -> Result<DetectionReport, DetectionError> {
        let report = if let Some(unity_data_dir) = Self::find_unity_data_dir(root) {
            Self::report_for_unity(root, &unity_data_dir)
        } else if let Some(shipping_exe) = Self::find_unreal_shipping_exe(root) {
            Self::report_for_unreal(root, &shipping_exe)
        } else if let Some(steam_api_dir) = Self::steam_api_dir_for(root, None) {
            // Generic: the Steamworks DLL can be x64 OR x86 (SpeedRunners and
            // many other 32-bit titles ship only steam_api.dll, with no _Data
            // or Shipping exe). steam_api_dir_for covers both.
            Self::report_for_generic(root, &steam_api_dir)
        } else {
            return Err(DetectionError::UnrecognizedGame(format!(
                "Could not identify the game in '{}': looked for a '<Game>_Data' folder \
                 (Unity), a '*-Win64-Shipping.exe' (Unreal) and any steam_api(64).dll, \
                 and found none of them.",
                root.display()
            )));
        };

        crate::desk_log_debug!(
            "online",
            "sm=uco2_detect event=done root={} engine={:?} arch={:?} steam_api_copies={} x86_extra_copies={} photon={:?} photon_layers=(rt={},fu={},bolt={}) ini_dir={} overlay_proxy={:?} conflicts={} steamstub={} steamless={}",
            report.game_root.display(),
            report.engine,
            report.arch,
            report.steam_api_paths.len(),
            report.x86_steam_api_paths.len(),
            report.backends.photon,
            report.backends.has_photon_realtime(),
            report.backends.has_photon_fusion(),
            report.backends.has_photon_bolt(),
            report.ini_dir.display(),
            report.overlay_proxy_name,
            report.conflicts.len(),
            report.steamstub_detected,
            report.steamless_applied
        );
        Ok(report)
    }

    // ------------------------------------------------------------------
    // Engine detection
    // ------------------------------------------------------------------

    /// First `<name>_Data` folder containing a real Unity marker
    /// (`Managed\` or `il2cpp_data\`). BFS: closest to the root wins.
    fn find_unity_data_dir(root: &Path) -> Option<PathBuf> {
        walk_dirs(root).into_iter().find(|dir| {
            let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
            name.ends_with(UNITY_DATA_SUFFIX)
                && (dir.join("Managed").is_dir() || dir.join("il2cpp_data").is_dir())
        })
    }

    /// First `*-Win64-Shipping.exe` executable, excluding CrashReport*.
    fn find_unreal_shipping_exe(root: &Path) -> Option<PathBuf> {
        walk_files(root).into_iter().find(|file| {
            let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let lower = name.to_ascii_lowercase();
            lower.ends_with(UNREAL_SHIPPING_SUFFIX) && !lower.contains(UNREAL_SKIP_SUBSTR)
        })
    }

    /// Directory of every `steam_api64.dll` found under `root`.
    fn steam_api64_dirs(root: &Path) -> Vec<PathBuf> {
        dll_dirs(root, STEAM_API64_DLL)
    }

    /// Directory of every 32-bit `steam_api.dll` found under `root`.
    fn steam_api32_dirs(root: &Path) -> Vec<PathBuf> {
        dll_dirs(root, STEAM_API_DLL)
    }

    /// The directory with the "right" `steam_api64.dll`: when several copies
    /// exist, the one next to the biggest exe wins (launchers and dedicated
    /// servers are a fraction of the real game).
    fn pick_steam_api64_dir(root: &Path) -> Option<PathBuf> {
        let dirs = Self::steam_api64_dirs(root);
        if dirs.is_empty() {
            return None;
        }
        dirs.into_iter().max_by_key(|dir| max_exe_bytes_in(dir))
    }

    // ------------------------------------------------------------------
    // Report per engine
    // ------------------------------------------------------------------

    fn report_for_unity(root: &Path, data_dir: &Path) -> DetectionReport {
        let arch = Self::arch_for(root);
        let steam_api_dir = Self::steam_api_dir_for(
            root,
            // Unity convention fallback: <Data>\Plugins\x86_64\
            Some(data_dir.join("Plugins").join("x86_64")),
        );
        let steam_api_paths = Self::steam_api_paths_for(root, arch, steam_api_dir.as_deref());
        let x86_steam_api_paths = Self::x86_steam_api_paths_for(root, arch);

        let mut backends = Self::detect_backends_unity(data_dir);
        Self::merge_common_backends(&mut backends, root, steam_api_dir.as_deref());

        let ini_dir = data_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.to_path_buf());

        // Derivatives computed BEFORE steam_api_dir/backends are moved into
        // the report (the borrow checker forbids uses after the move).
        let conflicts = Self::detect_conflicts(root, steam_api_dir.as_deref());
        let warnings = Self::warnings_for(root, arch, &backends);
        let steamless_applied = has_steamless_markers(root);

        // Unity convention: `<Game>_Data` sits next to `<Game>.exe`.
        let game_name = unity_game_name(data_dir);
        let game_exe = Self::pick_game_exe(&ini_dir, &game_name);
        let steamstub_detected = game_exe.as_deref().map(detect_steamstub).unwrap_or(false);

        let mut report = DetectionReport {
            game_root: root.to_path_buf(),
            engine: Engine::Unity,
            arch,
            game_exe,
            unity_data_dir: Some(data_dir.to_path_buf()),
            steam_api_dir,
            steam_api_paths,
            x86_steam_api_paths,
            ini_dir,
            overlay_proxy_name: None,
            backends,
            conflicts,
            steamless_applied,
            steamstub_detected,
            warnings,
        };
        report.overlay_proxy_name = overlay_target(&report)
            .ok()
            .map(|t| t.file_name.to_string());
        report
    }

    fn report_for_unreal(root: &Path, shipping_exe: &Path) -> DetectionReport {
        let arch = Self::arch_for(root);
        let exe_dir = shipping_exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.to_path_buf());
        // Unreal-convention fallback: the Shipping exe's dir.
        let steam_api_dir = Self::steam_api_dir_for(root, Some(exe_dir.clone()));
        let steam_api_paths = Self::steam_api_paths_for(root, arch, steam_api_dir.as_deref());
        let x86_steam_api_paths = Self::x86_steam_api_paths_for(root, arch);

        let mut backends = BackendReport::default();
        // ANSI strings of the online modules in the exe (URL literals are
        // UTF-16 and never match). Unreal monoliths may compile in the
        // marketplace PlayFab SDK without OnlineSubsystemPlayFab.
        if let Ok(scan) = read_for_scan(shipping_exe) {
            if contains_bytes(&scan, STR_EOS_SUBSYSTEM) {
                backends.eos = true;
            }
            if contains_bytes(&scan, STR_PLAYFAB_SUBSYSTEM)
                || contains_bytes(&scan, STR_PLAYFAB_CLIENT_API)
                || contains_bytes(&scan, STR_PLAYFAB_SETTINGS)
            {
                backends.playfab = true;
            }
            if contains_bytes(&scan, STR_PHOTON_UNITY_NETWORKING) {
                backends.photon = PhotonFlavor::Realtime;
                backends.photon_realtime = true;
            }
        }
        Self::merge_common_backends(&mut backends, root, steam_api_dir.as_deref());

        let conflicts = Self::detect_conflicts(root, steam_api_dir.as_deref());
        let warnings = Self::warnings_for(root, arch, &backends);
        let steamless_applied = has_steamless_markers(root);
        let steamstub_detected = detect_steamstub(shipping_exe);

        let mut report = DetectionReport {
            game_root: root.to_path_buf(),
            engine: Engine::Unreal,
            arch,
            game_exe: Some(shipping_exe.to_path_buf()),
            unity_data_dir: None,
            steam_api_dir,
            steam_api_paths,
            x86_steam_api_paths,
            ini_dir: exe_dir,
            overlay_proxy_name: None,
            backends,
            conflicts,
            steamless_applied,
            steamstub_detected,
            warnings,
        };
        report.overlay_proxy_name = overlay_target(&report)
            .ok()
            .map(|t| t.file_name.to_string());
        report
    }

    fn report_for_generic(root: &Path, steam_api_dir: &Path) -> DetectionReport {
        let arch = Self::arch_for(root);
        let steam_api_paths = Self::steam_api_paths_for(root, arch, Some(steam_api_dir));
        let x86_steam_api_paths = Self::x86_steam_api_paths_for(root, arch);
        let mut backends = BackendReport::default();
        Self::merge_common_backends(&mut backends, root, Some(steam_api_dir));

        let conflicts = Self::detect_conflicts(root, Some(steam_api_dir));
        let warnings = Self::warnings_for(root, arch, &backends);
        let steamless_applied = has_steamless_markers(root);

        let game_name = root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let game_exe = Self::pick_game_exe(steam_api_dir, game_name);
        let steamstub_detected = game_exe.as_deref().map(detect_steamstub).unwrap_or(false);

        let mut report = DetectionReport {
            game_root: root.to_path_buf(),
            engine: Engine::Generic,
            arch,
            game_exe,
            unity_data_dir: None,
            steam_api_dir: Some(steam_api_dir.to_path_buf()),
            steam_api_paths,
            x86_steam_api_paths,
            ini_dir: steam_api_dir.to_path_buf(),
            overlay_proxy_name: None,
            backends,
            conflicts,
            steamless_applied,
            steamstub_detected,
            warnings,
        };
        report.overlay_proxy_name = overlay_target(&report)
            .ok()
            .map(|t| t.file_name.to_string());
        report
    }

    // ------------------------------------------------------------------
    // Architecture and DLL placement
    // ------------------------------------------------------------------

    /// X86 only when `steam_api.dll` exists and no `steam_api64.dll` does.
    fn arch_for(root: &Path) -> GameArch {
        if Self::steam_api64_dirs(root).is_empty() && !Self::steam_api32_dirs(root).is_empty() {
            GameArch::X86
        } else {
            GameArch::X64
        }
    }

    /// Where to install the DLL: the "authoritative" location (where the game
    /// already keeps its copy), otherwise the convention fallback passed by
    /// the caller.
    fn steam_api_dir_for(root: &Path, convention_fallback: Option<PathBuf>) -> Option<PathBuf> {
        if let Some(best) = Self::pick_steam_api64_dir(root) {
            return Some(best);
        }
        // 32-bit game: first `steam_api.dll` found.
        let dirs = Self::steam_api32_dirs(root);
        if let Some(first) = dirs.first() {
            return Some(first.clone());
        }
        convention_fallback
    }

    /// Every `steam_api(64).dll` copy in the game tree for `arch`, deduplicated
    /// with the primary `steam_api_dir` copy placed first. Falls back to the
    /// convention target path when no copy exists on disk yet.
    fn steam_api_paths_for(
        root: &Path,
        arch: GameArch,
        primary_dir: Option<&Path>,
    ) -> Vec<PathBuf> {
        let dll_name = arch.steam_api_file_name();
        let dirs = match arch {
            GameArch::X64 => Self::steam_api64_dirs(root),
            GameArch::X86 => Self::steam_api32_dirs(root),
        };
        let mut paths = Vec::new();
        let push_unique = |list: &mut Vec<PathBuf>, candidate: PathBuf| {
            let key = candidate.to_string_lossy().to_ascii_lowercase();
            if !list
                .iter()
                .any(|existing| existing.to_string_lossy().to_ascii_lowercase() == key)
            {
                list.push(candidate);
            }
        };
        if let Some(dir) = primary_dir {
            push_unique(&mut paths, dir.join(dll_name));
        }
        for dir in dirs {
            push_unique(&mut paths, dir.join(dll_name));
        }
        paths
    }

    /// Extra 32-bit `steam_api.dll` copies inside a 64-bit game folder.
    /// Leaving one on Valve's DLL lets 32-bit helpers talk to Steam as the
    /// real app instead of the spoofed AppId.
    fn x86_steam_api_paths_for(root: &Path, arch: GameArch) -> Vec<PathBuf> {
        if arch != GameArch::X64 {
            return Vec::new();
        }
        let mut paths = Vec::new();
        for dir in Self::steam_api32_dirs(root) {
            let candidate = dir.join(STEAM_API_DLL);
            let key = candidate.to_string_lossy().to_ascii_lowercase();
            if !paths
                .iter()
                .any(|existing: &PathBuf| existing.to_string_lossy().to_ascii_lowercase() == key)
            {
                paths.push(candidate);
            }
        }
        paths
    }

    // ------------------------------------------------------------------
    // Backend detection
    // ------------------------------------------------------------------

    /// Backends from the Unity contents (Mono `Managed\` or IL2CPP metadata).
    fn detect_backends_unity(data_dir: &Path) -> BackendReport {
        let mut backends = BackendReport::default();
        let managed = data_dir.join("Managed");
        let metadata = data_dir
            .join("il2cpp_data")
            .join("Metadata")
            .join("global-metadata.dat");

        if managed.is_dir() {
            // ---- Mono: file presence in the managed assemblies ----
            backends.photon_fusion = managed.join("Fusion.Realtime.dll").is_file();
            backends.photon_realtime = managed.join("PhotonUnityNetworking.dll").is_file()
                || managed.join("PhotonRealtime.dll").is_file();
            backends.photon_bolt = managed.join("bolt.dll").is_file()
                || managed.join("Photon.Bolt.dll").is_file()
                || managed.join("PhotonBolt.dll").is_file();
            backends.photon_voice = managed.join("PhotonVoice.dll").is_file()
                || managed.join("PhotonVoice.PUN.dll").is_file();
            backends.playfab = managed.join("PlayFabAllSDK.dll").is_file()
                || has_glob(&managed, "PlayFab", ".dll");
            backends.coherence = managed.join("Coherence.Toolkit.dll").is_file();
        } else if metadata.is_file() {
            // ---- IL2CPP: strings in global-metadata.dat ----
            let scan = read_for_scan(&metadata).unwrap_or_default();
            backends.photon_fusion = contains_bytes(&scan, STR_FUSION);
            backends.photon_realtime = contains_bytes(&scan, STR_LOAD_BALANCING)
                || contains_bytes(&scan, STR_PHOTON_NETWORK);
            backends.photon_bolt = contains_bytes(&scan, STR_BOLT_RUNTIME_SETTINGS)
                || contains_bytes(&scan, STR_PHOTON_BOLT);
            backends.photon_voice = contains_bytes(&scan, STR_PHOTON_VOICE);
            backends.playfab = contains_bytes(&scan, STR_PLAYFAB_SETTINGS);
            backends.coherence = contains_bytes(&scan, STR_COHERENCE_BRIDGE);
        }

        // Primary flavor priority: Fusion > Bolt > Realtime > None.
        // Bolt takes precedence over Realtime because Bolt games frequently
        // bundle PhotonRealtime.dll for Bolt's cloud path yet require Bolt's
        // KeepGameApp constraint.
        backends.photon = if backends.photon_fusion {
            PhotonFlavor::Fusion
        } else if backends.photon_bolt {
            PhotonFlavor::Bolt
        } else if backends.photon_realtime {
            PhotonFlavor::Realtime
        } else {
            PhotonFlavor::None
        };

        backends
    }

    /// Backends shared by every engine (SDK files in the game).
    fn merge_common_backends(
        backends: &mut BackendReport,
        root: &Path,
        steam_api_dir: Option<&Path>,
    ) {
        // EOS: native SDK anywhere in the game (file presence > string scan).
        if !backends.eos {
            backends.eos = walk_files(root).into_iter().any(|file| {
                let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
                name == EOS_DLL_SHIPPING || name == EOS_DLL
            });
        }

        // Native PlayFab next to the Steamworks DLL (No Man's Sky and similar).
        if !backends.playfab {
            if let Some(dir) = steam_api_dir {
                backends.playfab =
                    dir.join("PartyWin.dll").is_file() || has_glob(dir, "PlayFab", ".dll");
            }
        }

        // coherence: the schema ships in every build, so it is the best
        // marker; the file may be missing (embedded schema) — then the Unity
        // markers above already covered it.
        if !backends.coherence {
            backends.coherence = walk_files(root)
                .into_iter()
                .any(|file| file.file_name().and_then(|n| n.to_str()) == Some(COHERENCE_SCHEMA));
        }
    }

    // ------------------------------------------------------------------
    // Conflicts and leftover heuristics
    // ------------------------------------------------------------------

    /// Competing emulators to neutralize before deploy.
    /// OFME/SteamFix: whole tree (Unreal packs sit next to the Shipping exe,
    /// not next to steam_api). Generic proxies: only next to the Steamworks
    /// DLL, as before.
    fn detect_conflicts(root: &Path, steam_api_dir: Option<&Path>) -> Vec<Conflict> {
        let mut conflicts = Vec::new();

        let cold_client = root.join(COLD_CLIENT_INI);
        if cold_client.is_file() {
            conflicts.push(Conflict::ColdClientLoader(cold_client));
        }

        let foreign = crate::online::foreign::scan(root);
        for path in &foreign.files {
            conflicts.push(crate::online::foreign::conflict_for_ofme_file(path));
        }

        let Some(dir) = steam_api_dir else {
            return conflicts;
        };

        // winmm next to steam_api is a competing loader to quarantine at
        // deploy, even with no OFME sibling (which alone is not OFME).
        // Skip standalone winmm.dll when union-crax.ini is already in the same
        // directory (UCO2 deploys winmm.dll as its own overlay proxy; OFME
        // packs with winmm.dll + OFME sibling were already flagged above).
        let has_local_uco2_ini = dir.join("union-crax.ini").is_file();
        for name in ["winmm.dll", "winmm.ini", "winmm.txt"] {
            if name == "winmm.dll" && has_local_uco2_ini {
                if dir.join(name).is_file() {
                    crate::desk_log_debug!(
                        "online",
                        "sm=uco2_detect event=skip_uco2_winmm path={}",
                        dir.join(name).display()
                    );
                }
                continue;
            }
            let path = dir.join(name);
            if path.is_file()
                && !conflicts
                    .iter()
                    .any(|c| matches!(c, Conflict::NamedFixFile(p) if p == &path))
            {
                conflicts.push(Conflict::NamedFixFile(path));
            }
        }

        let named_fix_proxy = conflicts.iter().any(|conflict| match conflict {
            Conflict::NamedFixFile(path) => path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("winmm.dll"))
                .unwrap_or(false),
            _ => false,
        });

        // Generic proxies only when NO named loader (winmm) is already there:
        // otherwise we risk touching the UCO2 overlay shim.
        if !named_fix_proxy {
            for name in PROXY_DLLS {
                let path = dir.join(name);
                if is_overlay_proxy_name(&path) {
                    continue;
                }
                if path.is_file()
                    && fs::metadata(&path)
                        .map(|meta| meta.len() < UCO_PROXY_MAX_BYTES)
                        .unwrap_or(false)
                {
                    conflicts.push(Conflict::ProxyDll(path));
                }
            }
        }

        conflicts
    }

    /// Factual warnings for the UI (never blocks: decisions belong to the user).
    fn warnings_for(root: &Path, arch: GameArch, backends: &BackendReport) -> Vec<String> {
        let mut warnings = Vec::new();

        if root.join(COLD_CLIENT_INI).is_file() {
            warnings.push(
                "Detected a gbe/ColdClientLoader setup (steamclient64.ini): launch the \
                 real game exe, not the loader. UCOnline2 is a passthrough and needs \
                 the real Steam client."
                    .to_string(),
            );
        }

        if arch == GameArch::X86 {
            warnings
                .push("32-bit game: the x86 build (steam_api.dll) will be installed.".to_string());
        }

        if backends.has_photon_bolt() {
            warnings.push(
                "Photon Bolt detected. Bolt-specific networking is not implemented; \
                 KeepGameApp can preserve the game's Bolt AppId, but connection success \
                 depends on Bolt's auth policy and is not guaranteed."
                    .to_string(),
            );
            let mut others = Vec::new();
            if backends.has_photon_realtime() {
                others.push("Realtime");
            }
            if backends.has_photon_fusion() {
                others.push("Fusion");
            }
            if !others.is_empty() {
                warnings.push(format!(
                    "Photon Bolt was detected alongside {}. KeepGameApp applies to all \
                     detected Photon protocols in this game.",
                    others.join(" and ")
                ));
            }
        }

        if !backends.has_any() {
            warnings.push(
                "No secondary backend detected: if multiplayer is pure Steam P2P \
                 (lobbies/P2P) no plugin is needed, test it bare first."
                    .to_string(),
            );
        }

        warnings
    }

    /// The game's main executable in `dir`, picked with heuristics that
    /// avoid false positives (UnityCrashHandler64.exe is bigger than
    /// REPO.exe but is not the game):
    ///   1. stem EXACTLY matching `expected_name`
    ///      (Unity convention: `<Game>_Data` sits next to `<Game>.exe`);
    ///   2. stem containing `expected_name` or vice versa;
    ///   3. the biggest among non-helper candidates;
    ///   4. fallback: the biggest overall (never None when an .exe exists).
    fn pick_game_exe(dir: &Path, expected_name: &str) -> Option<PathBuf> {
        let all = list_exes(dir);
        let playable: Vec<PathBuf> = all
            .iter()
            .filter(|p| !is_non_game_exe(p))
            .cloned()
            .collect();
        let pool = if playable.is_empty() { &all } else { &playable };

        if let Some(exact) = pool.iter().find(|p| exe_stem_eq(p, expected_name)) {
            return Some(exact.clone());
        }
        if let Some(partial) = pool.iter().find(|p| exe_stem_contains(p, expected_name)) {
            return Some(partial.clone());
        }
        biggest_exe(pool)
    }
}

// ----------------------------------------------------------------------
// Module helpers (private)
// ----------------------------------------------------------------------

fn dll_dirs(root: &Path, dll_name: &str) -> Vec<PathBuf> {
    walk_files(root)
        .into_iter()
        .filter(|file| file.file_name().and_then(|n| n.to_str()) == Some(dll_name))
        .filter_map(|file| file.parent().map(Path::to_path_buf))
        .collect()
}

/// Biggest `.exe` size directly inside `dir` (0 when none).
fn max_exe_bytes_in(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let is_exe = path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("exe"))
                .unwrap_or(false);
            if !is_exe {
                return None;
            }
            fs::metadata(&path).ok().map(|meta| meta.len())
        })
        .max()
        .unwrap_or(0)
}

/// True when `dir` holds a file named `prefix*` + `suffix`.
fn has_glob(dir: &Path, prefix: &str, suffix: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        name.starts_with(prefix) && name.ends_with(suffix)
    })
}

/// True when a Steamless backup or an unapplied output is present.
fn has_steamless_markers(root: &Path) -> bool {
    walk_files(root).into_iter().any(|file| {
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        is_steamless_backup_name(name) || is_steamless_unpacked_name(name)
    })
}

/// Substrings identifying executables that are NEVER the game: engine
/// helpers (UnityCrashHandler*, CrashReportClient*), uninstallers
/// (unins000.exe) and installers. The substring is deliberately generic to
/// cover every known variant.
fn is_non_game_exe(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    const NON_GAME_SUBSTR: &[&str] = &[
        "unitycrashhandler",
        "crashreport",
        "unins",
        "uninstall",
        "installer",
        "setup",
    ];
    NON_GAME_SUBSTR.iter().any(|marker| name.contains(marker))
}

/// `.exe` files directly inside `dir`.
fn list_exes(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut exes: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
        })
        .collect();
    exes.sort();
    exes
}

/// The biggest `.exe` among the candidates (0 candidates => None).
fn biggest_exe(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .max_by_key(|path| fs::metadata(path).map(|meta| meta.len()).unwrap_or(0))
        .cloned()
}

/// Exe stem equal (case-insensitive) to the expected name.
fn exe_stem_eq(path: &Path, expected: &str) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(|stem| stem.eq_ignore_ascii_case(expected))
        .unwrap_or(false)
}

/// Stem of the exe containing the expected name, or vice versa (case-insensitive).
fn exe_stem_contains(path: &Path, expected: &str) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let stem_l = stem.to_ascii_lowercase();
    let expected_l = expected.to_ascii_lowercase();
    !expected_l.is_empty() && (stem_l.contains(&expected_l) || expected_l.contains(&stem_l))
}

/// Game name from the Unity `<Game>_Data` folder (stem minus `_Data`).
fn unity_game_name(data_dir: &Path) -> String {
    data_dir
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|stem| {
            stem.strip_suffix(UNITY_DATA_SUFFIX)
                .unwrap_or(stem)
                .to_string()
        })
        .unwrap_or_default()
}

fn is_overlay_proxy_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            OVERLAY_PROXY_NAMES
                .iter()
                .any(|wanted| n.eq_ignore_ascii_case(wanted))
        })
        .unwrap_or(false)
}

fn looks_like_phasmophobia(detection: &DetectionReport) -> bool {
    let name_hit = |path: &Path| {
        path.file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase().contains("phasmophobia"))
            .unwrap_or(false)
    };
    name_hit(&detection.game_root)
        || detection.game_exe.as_deref().map(name_hit).unwrap_or(false)
        || detection
            .ini_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase().contains("phasmophobia"))
            .unwrap_or(false)
}

/// Reads the DLL names statically imported by a Windows PE executable.
///
/// Best-effort: packed or malformed executables return an empty list, which
/// callers treat as "unknown" rather than "imports nothing".
pub fn read_pe_imports(exe_path: &Path) -> Vec<String> {
    let Ok(data) = fs::read(exe_path) else {
        return Vec::new();
    };
    parse_pe_imports(&data)
}

fn parse_pe_imports(data: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let read_u16 = |off: usize| -> Option<u16> {
        let bytes: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
        Some(u16::from_le_bytes(bytes))
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let bytes: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    };

    let Some(pe_off_u32) = read_u32(0x3C) else {
        return names;
    };
    let pe = pe_off_u32 as usize;
    if pe == 0 || read_u32(pe) != Some(0x0000_4550) {
        return names;
    }
    let opt = pe + 24;
    let Some(magic) = read_u16(opt) else {
        return names;
    };
    let data_dirs = match magic {
        0x020B => opt + 112, // PE32+
        0x010B => opt + 96,  // PE32
        _ => return names,
    };
    let Some(import_rva) = read_u32(data_dirs + 8) else {
        return names;
    };
    if import_rva == 0 {
        return names;
    }
    let Some(section_count) = read_u16(pe + 6) else {
        return names;
    };
    let Some(opt_size) = read_u16(pe + 20) else {
        return names;
    };
    let sections = opt + opt_size as usize;

    let rva_to_offset = |rva: u32| -> Option<usize> {
        for i in 0..section_count as usize {
            let s = sections.checked_add(i.checked_mul(40)?)?;
            let vsize = read_u32(s + 8)?;
            let va = read_u32(s + 12)?;
            let rsize = read_u32(s + 16)?;
            let raw = read_u32(s + 20)?;
            let span = vsize.max(rsize);
            if rva >= va && rva < va.saturating_add(span) {
                return (rva - va).checked_add(raw).map(|v| v as usize);
            }
        }
        None
    };

    let Some(mut desc) = rva_to_offset(import_rva) else {
        return names;
    };
    // IMAGE_IMPORT_DESCRIPTOR is 20 bytes; list ends with an all-zero entry.
    for _ in 0..4096 {
        let Some(first_thunk) = read_u32(desc) else {
            break;
        };
        let Some(name_rva) = read_u32(desc + 12) else {
            break;
        };
        if name_rva == 0 && first_thunk == 0 {
            break;
        }
        if let Some(name_off) = rva_to_offset(name_rva) {
            if let Some(slice) = data.get(name_off..) {
                if let Some(end) = slice.iter().position(|&b| b == 0) {
                    if end > 0 {
                        names.push(String::from_utf8_lossy(&slice[..end]).into_owned());
                    }
                }
            }
        }
        desc += 20;
    }
    names
}

/// Early overlay proxy destination, or the reason for skipping.
///
/// Unity → `version.dll` next to the exe; Unreal → `winmm.dll` next to
/// the Shipping exe; Generic → inspect PE imports (`winmm.dll` first, then
/// `version.dll`, falling back to `version.dll` when packed/hidden). x64 only.
/// Phasmophobia is denylisted (it inventories files).
pub fn overlay_target(detection: &DetectionReport) -> Result<OverlayTarget, &'static str> {
    if detection.arch != GameArch::X64 {
        return Err("Overlay proxy is x64-only.");
    }
    if looks_like_phasmophobia(detection) {
        return Err("Phasmophobia rejects an extra version.dll; overlay proxy skipped.");
    }
    match detection.engine {
        Engine::Unity => Ok(OverlayTarget {
            file_name: "version.dll",
            path: detection.ini_dir.join("version.dll"),
            inferred: true,
        }),
        Engine::Unreal => {
            let dir = detection
                .game_exe
                .as_ref()
                .and_then(|exe| exe.parent())
                .unwrap_or(&detection.ini_dir);
            Ok(OverlayTarget {
                file_name: "winmm.dll",
                path: dir.join("winmm.dll"),
                inferred: true,
            })
        }
        Engine::Generic => {
            let imports = detection
                .game_exe
                .as_deref()
                .map(read_pe_imports)
                .unwrap_or_default();
            let imports_dll =
                |wanted: &str| imports.iter().any(|name| name.eq_ignore_ascii_case(wanted));
            let (file_name, inferred) = if imports_dll("winmm.dll") {
                ("winmm.dll", true)
            } else if imports_dll("version.dll") {
                ("version.dll", true)
            } else {
                ("version.dll", false)
            };
            crate::desk_log_debug!(
                "online",
                "sm=uco2_detect event=pe_import_proxy exe={:?} imports_count={} chosen={} inferred={}",
                detection.game_exe,
                imports.len(),
                file_name,
                inferred
            );
            Ok(OverlayTarget {
                file_name,
                path: detection.ini_dir.join(file_name),
                inferred,
            })
        }
    }
}
