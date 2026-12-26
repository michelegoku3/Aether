//! UCOnline2 engine domain types (`online`).
//!
//! No Tauri dependency: these structs travel between the pure engine and the
//! Tauri commands, and are serialized to the UI. Rule: modules in this crate
//! reference `crate::online::types` ONLY here.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Detected game engine (UCOnline2 patch.bat rules).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Unity,
    Unreal,
    Generic,
}

/// The game's Steamworks binary architecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GameArch {
    X64,
    X86,
}

impl GameArch {
    /// Steamworks DLL name to install for this architecture.
    pub fn steam_api_file_name(self) -> &'static str {
        match self {
            GameArch::X64 => "steam_api64.dll",
            GameArch::X86 => "steam_api.dll",
        }
    }
}

/// Detected primary Photon variant (`photon_universal` is one plugin DLL,
/// while the INI section differs across Realtime, Fusion and Bolt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PhotonFlavor {
    #[default]
    None,
    Realtime,
    Fusion,
    Bolt,
}

/// Secondary multiplayer backends detected in the game.
///
/// Each flag maps to a UCOnline2 plugin to deploy (or offer to the user)
/// during configuration. Games can ship multiple Photon layers simultaneously
/// (e.g. Bolt + Realtime for Bolt's cloud path), so individual layer flags
/// complement the primary `photon` flavor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendReport {
    pub photon: PhotonFlavor,
    #[serde(default)]
    pub photon_realtime: bool,
    #[serde(default)]
    pub photon_fusion: bool,
    #[serde(default)]
    pub photon_bolt: bool,
    pub photon_voice: bool,
    pub eos: bool,
    pub playfab: bool,
    pub coherence: bool,
}

impl BackendReport {
    /// True when any Photon layer (Realtime, Fusion or Bolt) was detected.
    pub fn has_photon(&self) -> bool {
        self.photon != PhotonFlavor::None
            || self.photon_realtime
            || self.photon_fusion
            || self.photon_bolt
    }

    pub fn has_photon_realtime(&self) -> bool {
        self.photon_realtime || self.photon == PhotonFlavor::Realtime
    }

    pub fn has_photon_fusion(&self) -> bool {
        self.photon_fusion || self.photon == PhotonFlavor::Fusion
    }

    pub fn has_photon_bolt(&self) -> bool {
        self.photon_bolt || self.photon == PhotonFlavor::Bolt
    }

    /// True when at least one secondary backend was detected.
    pub fn has_any(&self) -> bool {
        self.has_photon() || self.photon_voice || self.eos || self.playfab || self.coherence
    }
}

/// Competing emulators/proxies to quarantine (moved into the backup dir)
/// before deploy, otherwise they fight UCOnline2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "path", rename_all = "camelCase")]
pub enum Conflict {
    /// gbe/ColdClientLoader setup (`steamclient64.ini`): injects its own
    /// steamclient and breaks UCOnline2 passthrough.
    ColdClientLoader(PathBuf),
    /// SteamFix emulator (`SteamFix64.dll`).
    SteamFix(PathBuf),
    /// OFME emulator (`OnlineFix64.dll`) — the online-fix.me crack pack.
    /// OFME and AetherOnline are different stacks: this variant represents
    /// OFME files found on disk, never the Aether mode.
    /// Explicit rename: with rename_all=camelCase "OFME" would become "oFME".
    #[serde(rename = "ofme")]
    Ofme(PathBuf),
    /// Named files of a fix (`winmm.dll`, `dlllist.txt`, ...).
    NamedFixFile(PathBuf),
    /// Small generic proxy DLL (`version.dll`, `dxgi.dll`, ... < 300 KiB).
    ProxyDll(PathBuf),
}

/// Outcome of a game installation inspection: every fact needed to decide
/// whether/how to deploy UCOnline2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectionReport {
    /// Game installation root (for DLC harvest and operations).
    pub game_root: PathBuf,
    pub engine: Engine,
    pub arch: GameArch,
    /// Main game executable (Shipping exe for Unreal, otherwise the biggest
    /// next to the Steamworks DLL). Used by the UI and for the "game running"
    /// pre-flight at deploy time.
    pub game_exe: Option<PathBuf>,
    /// For Unity: the `<Game>_Data` folder (with `Managed\` or `il2cpp_data\`).
    pub unity_data_dir: Option<PathBuf>,
    /// Where the UCOnline2 DLL will be installed (where the game already keeps
    /// its `steam_api(64).dll`, falling back to engine conventions).
    pub steam_api_dir: Option<PathBuf>,
    /// Every `steam_api(64).dll` copy found for the detected architecture, with
    /// the primary copy (inside `steam_api_dir`) first. Games that ship both a
    /// root copy and a `<Data>/Plugins/x86_64/` copy need all copies replaced.
    #[serde(default)]
    pub steam_api_paths: Vec<PathBuf>,
    /// Extra 32-bit `steam_api.dll` copies found inside a 64-bit game tree.
    /// Always empty for 32-bit games (their copies live in `steam_api_paths`).
    #[serde(default)]
    pub x86_steam_api_paths: Vec<PathBuf>,
    /// Where `union-crax.ini` goes: the running exe's directory (for Unreal
    /// NOT the game root — an ini there would be ignored).
    pub ini_dir: PathBuf,
    /// Planned early overlay proxy filename (`version.dll` or `winmm.dll`),
    /// or `None` when the proxy is unsupported or denylisted for this game.
    #[serde(default)]
    pub overlay_proxy_name: Option<String>,
    pub backends: BackendReport,
    pub conflicts: Vec<Conflict>,
    /// True when Steamless already processed a game executable (Steamless
    /// backup or `.unpacked.exe` output present).
    pub steamless_applied: bool,
    /// True when the main exe has a `.bind` section with a SteamStub 1.x–3.x
    /// signature (GetStubbedLol can hook it at runtime).
    #[serde(default)]
    pub steamstub_detected: bool,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Configuration options (UI payload → enable_online)
// ---------------------------------------------------------------------------

/// Photon options: custom app GUIDs or `keep_game_app` (anonymous auth on
/// the game's own Photon app).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhotonOptions {
    pub realtime_guid: String,
    pub voice_guid: String,
    pub fusion_guid: String,
    /// Anonymous auth on the game's own Photon app (overrides custom GUIDs).
    #[serde(default)]
    pub keep_game_app: bool,
    /// Optional Photon nickname override (empty = Steam persona name).
    #[serde(default)]
    pub nickname: String,
    /// Detailed Photon plugin logging (`VerboseLog=1`).
    #[serde(default)]
    pub verbose_log: bool,
}

/// EOS_custom options. Release builds ship baked-in default Epic credentials,
/// so all five credential fields are optional; `keep_game_app` keeps the game's
/// own Epic app with Device ID login.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EosOptions {
    pub product_id: String,
    pub sandbox_id: String,
    pub deployment_id: String,
    pub client_id: String,
    pub client_secret: String,
    /// Device ID login on the game's own Epic app (ignores custom credentials).
    #[serde(default)]
    pub keep_game_app: bool,
    /// Non-presence lobbies + integrated-platform off (`NoPresence=1`).
    #[serde(default)]
    pub no_presence: bool,
    /// Anonymous/DeviceId auth (`AnonAuth=1`).
    #[serde(default)]
    pub anon_auth: bool,
    /// Steam account auth passthrough (`SteamAccounts=1`).
    #[serde(default)]
    pub steam_accounts: bool,
    /// Detailed EOS plugin logging (`VerboseLog=1`).
    #[serde(default)]
    pub verbose_log: bool,
    /// Optional display name override (empty = Steam persona name).
    #[serde(default)]
    pub display_name: String,
}

/// PlayFab options: custom TitleId, community SHARED TitleId, or
/// `keep_game_title` (anonymous login on the game's own PlayFab title).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayfabOptions {
    pub title_id: String,
    /// Shared community TitleId (`1D861F`), same pattern as coherence SHARED.
    #[serde(default)]
    pub use_shared: bool,
    /// Anonymous login on the game's own PlayFab title (`KeepGameTitle=1`).
    #[serde(default)]
    pub keep_game_title: bool,
    /// Detailed PlayFab plugin logging (`VerboseLog=1`).
    #[serde(default)]
    pub verbose_log: bool,
}

/// Coherence runtime key: your own (project with uploaded schema) or
/// the shared community project (SHARED — availability not guaranteed).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoherenceOptions {
    pub runtime_key: String,
    pub use_shared: bool,
    /// Optional coherence ProjectId (`ProjectId=...`).
    #[serde(default)]
    pub project_id: String,
    /// Launch local replication server (`LaunchReplicationServer=true`).
    #[serde(default)]
    pub launch_replication_server: bool,
}

/// Full online activation request (from the UI panel).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineEnableRequest {
    /// The game's REAL AppId (pre-filled by the UI with the library id).
    pub og_app_id: u32,
    /// AppId spoofed in front of Steam (Spacewar).
    pub spoof_app_id: u32,
    /// [Settings] VerboseLog: detailed UCO2 logs (default false).
    pub verbose_log: bool,
    /// [Settings] ForceOwnership: report the game as owned (default true).
    #[serde(default = "default_true")]
    pub force_ownership: bool,
    /// [Settings] PassthroughTicket: forward Steam auth tickets unmodified.
    #[serde(default)]
    pub passthrough_ticket: bool,
    /// [Settings] EmulateTicket: ticket emulation with ogAppId.
    pub emulate_ticket: bool,
    /// [Settings] WarnOverlayDisabled: warning when the overlay is disabled.
    pub warn_overlay_disabled: bool,
    /// [Settings] SDR: Steam Datagram Relay context (deprecated in UCO2).
    pub sdr: bool,
    /// [Settings] LoadOverlay. Default false under Aether (Steam injects its
    /// own overlay aligned to 480 via AetherDLL).
    #[serde(default)]
    pub load_overlay: bool,
    /// [Settings] LogOverlay: writes steam_overlay.log next to the exe.
    #[serde(default)]
    pub log_overlay: bool,
    /// [Settings] GetStubbedLol: runtime SteamStub patch.
    #[serde(default)]
    pub get_stubbed_lol: bool,
    /// [Settings] InventoryAutoGrant: auto-grant Steam inventory items.
    #[serde(default)]
    pub inventory_auto_grant: bool,
    /// [Settings] RealAppIdEnv: expose real AppId in SteamAppId env var.
    #[serde(default)]
    pub real_app_id_env: bool,
    /// [Settings] RealFriendGame: report friends on spoofAppId as playing ogAppId.
    #[serde(default)]
    pub real_friend_game: bool,
    /// [Settings] LocalSaves: isolate ISteamRemoteStorage into `<game>\uco_cloud\`.
    #[serde(default = "default_true")]
    pub local_saves: bool,
    /// [Settings] Client: SteamClient() pin for old SDKs (e.g. "017"). Empty = unset.
    #[serde(default)]
    pub client: String,
    /// [DLC] UnlockAll: unlocks every DLC (default true in the UI).
    pub unlock_all_dlc: bool,
    /// Manual [DLC] lines (`appid=name` per line), merged on top of harvested DLC.
    #[serde(default)]
    pub manual_dlc: String,
    /// [VersionProxy] LoadDLLsEarly override: `None` = auto (`true` when any
    /// plugin is deployed), `Some(bool)` = forced on/off.
    #[serde(default)]
    pub load_dlls_early: Option<bool>,
    /// [VersionProxy] RequireSteam: abort launch if Steam is not running (default true).
    #[serde(default = "default_true")]
    pub require_steam: bool,
    /// Photon plugin deploy (UI toggle, default off like EOS).
    pub deploy_photon: bool,
    pub photon: PhotonOptions,
    pub eos: EosOptions,
    pub playfab: PlayfabOptions,
    pub coherence: CoherenceOptions,
    /// EOS_custom deploy (default: true when EOS detected).
    pub deploy_eos_custom: bool,
    /// Early overlay proxy deploy (`version.dll` / `winmm.dll`).
    #[serde(default = "default_true")]
    pub deploy_overlay_proxy: bool,
}

fn default_true() -> bool {
    true
}

impl Default for OnlineEnableRequest {
    fn default() -> Self {
        Self {
            og_app_id: 0,
            spoof_app_id: 480,
            verbose_log: false,
            force_ownership: true,
            passthrough_ticket: false,
            emulate_ticket: false,
            warn_overlay_disabled: false,
            sdr: false,
            load_overlay: false,
            log_overlay: false,
            get_stubbed_lol: false,
            inventory_auto_grant: false,
            real_app_id_env: false,
            real_friend_game: false,
            local_saves: true,
            client: String::new(),
            unlock_all_dlc: true,
            manual_dlc: String::new(),
            load_dlls_early: None,
            require_steam: true,
            deploy_photon: false,
            photon: PhotonOptions::default(),
            eos: EosOptions::default(),
            playfab: PlayfabOptions::default(),
            coherence: CoherenceOptions::default(),
            deploy_eos_custom: false,
            deploy_overlay_proxy: true,
        }
    }
}

impl OnlineEnableRequest {
    /// Enforces the UCOnline2 flags that Aether manages to prevent conflicts
    /// with AetherDLL (Steam Cloud isolation, native 480 overlay injection,
    /// Steamless offline unpacking, mandatory Steam launch, deprecated SDR).
    /// Returns the normalized request and the list of fields that were overridden.
    pub fn with_aether_managed_locks(&self) -> (Self, Vec<&'static str>) {
        let mut normalized = self.clone();
        let mut overridden = Vec::new();
        if !normalized.local_saves {
            normalized.local_saves = true;
            overridden.push("localSaves=true");
        }
        if !normalized.force_ownership {
            normalized.force_ownership = true;
            overridden.push("forceOwnership=true");
        }
        if !normalized.require_steam {
            normalized.require_steam = true;
            overridden.push("requireSteam=true");
        }
        if normalized.load_overlay {
            normalized.load_overlay = false;
            overridden.push("loadOverlay=false");
        }
        if normalized.get_stubbed_lol {
            normalized.get_stubbed_lol = false;
            overridden.push("getStubbedLol=false");
        }
        if normalized.sdr {
            normalized.sdr = false;
            overridden.push("sdr=false");
        }
        (normalized, overridden)
    }
}

// ---------------------------------------------------------------------------
// Persisted record (per-game UCOnline2 state)
// ---------------------------------------------------------------------------

/// Record of a game with online enabled. Persisted in
/// `<AetherData>/state/uc_online2.json` (key: app_id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineRecord {
    pub app_id: u32,
    /// Epoch timestamp (seconds) of the activation.
    pub enabled_at: u64,
    /// UCO2 bundle version used (e.g. "v1.19.3"), when known.
    pub bundle_version: Option<String>,
    pub og_app_id: u32,
    pub spoof_app_id: u32,
    /// Path of the written `union-crax.ini` (for reconciliation/status).
    pub ini_path: PathBuf,
    /// Path of the installed Steamworks DLL (for reconciliation/status).
    pub steam_api_path: PathBuf,
    /// Every installed Steamworks DLL copy (primary first). Empty in legacy
    /// records written before multi-copy deployment; use `effective_steam_api_paths`.
    #[serde(default)]
    pub steam_api_paths: Vec<PathBuf>,
    /// Extra 32-bit `steam_api.dll` copies deployed inside a 64-bit game folder.
    #[serde(default)]
    pub x86_steam_api_paths: Vec<PathBuf>,
    pub arch: GameArch,
    /// Deployed plugins (file names, e.g. "photon_universal").
    pub backends_deployed: Vec<String>,
    /// Deploy backup folder path (journal + originals).
    pub backup_dir: PathBuf,
    /// Deployed overlay proxy (`version.dll` / `winmm.dll`), when present.
    #[serde(default)]
    pub overlay_proxy_path: Option<PathBuf>,
}

impl OnlineRecord {
    /// All Steamworks DLL paths tracked by this record (primary architecture +
    /// any extra 32-bit copies in a 64-bit game), falling back to the single
    /// `steam_api_path` for legacy records.
    pub fn effective_steam_api_paths(&self) -> Vec<&std::path::Path> {
        let mut paths = if self.steam_api_paths.is_empty() {
            vec![self.steam_api_path.as_path()]
        } else {
            self.steam_api_paths.iter().map(PathBuf::as_path).collect()
        };
        paths.extend(self.x86_steam_api_paths.iter().map(PathBuf::as_path));
        paths
    }
}

// ---------------------------------------------------------------------------
// Plan, prerequisites and state
// ---------------------------------------------------------------------------

/// Prerequisites computed at plan time (no disk effects).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prerequisites {
    pub bundle_ok: bool,
    pub bundle_version: Option<String>,
    pub steam_api_dir_writable: bool,
    pub errors: Vec<String>,
}

/// Result of `plan_online`: everything the UI needs to decide.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlinePlan {
    pub detection: DetectionReport,
    pub prerequisites: Prerequisites,
    pub current: Option<OnlineRecord>,
    /// Notice ⚠ for the UI (detection warnings + operational notes, one group).
    pub notices: Vec<String>,
}

/// Reconciled state of a game vs UCOnline2 (files on disk are the truth,
/// the record is just an index).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnlineStateKind {
    NotConfigured,
    Enabled,
    /// The record exists but the files (ini/dll) are no longer on disk.
    Broken,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineStatus {
    pub state: OnlineStateKind,
    pub record: Option<OnlineRecord>,
}

/// Outcome of `enable_online` / `disable_online`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineActionResult {
    pub success: bool,
    pub message: String,
    pub record: Option<OnlineRecord>,
    /// Journal-less Disable: the user must confirm before known UCO2 files are
    /// removed. Not an error, so the UI can show a dedicated confirmation.
    #[serde(default)]
    pub confirmation_required: bool,
    /// Post-action notice (e.g. verify game file integrity after a cleanup).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}
