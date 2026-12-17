use std::path::{Path, PathBuf};

const LOCAL_DATA_DIR_NAME: &str = "AetherData";

/// Centralized path resolver for AetherDesk.
///
/// ## Portable distribution (ZIP)
/// AetherDesk is a self-contained portable folder: executable, tools and data
/// all live together. The whole Aether folder holds everything inside itself —
/// nothing in `AppData\Local` or `AppData\Roaming`. Solution: both the
/// executable and `AetherData` live inside the same installation folder
/// (`install_root/`). Layout:
///
///   <where-the-user-unpacks-it>/AetherDesk\
///     ├─ AetherDesk.exe
///     ├─ ExternalTools\Steamless\...
///     └─ AetherData\
///         ├─ config\themes\*.css
///         ├─ config\wallpapers\*.jpg
///         ├─ config\settings.json
///         └─ backup\...
pub struct LocalAppPaths;

impl LocalAppPaths {
    /// Folder containing the executable.
    /// With `currentUser` → `%LOCALAPPDATA%\AetherDesk\`
    /// With `Program Files` (old installs) → `C:\Program Files\AetherDesk\`
    pub fn install_root() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|parent| parent.to_path_buf()))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    /// Data root for an explicit install root. The `--apply-update` helper runs
    /// from a copy in `%TEMP%`, where `install_root()` would resolve to the copy
    /// beside it instead of the installation being updated.
    pub fn data_root_for_root(root: &Path) -> PathBuf {
        root.join(LOCAL_DATA_DIR_NAME)
    }

    /// Primary and only path: `<install_root>/AetherData`.
    pub fn data_root() -> PathBuf {
        Self::data_root_for_root(&Self::install_root())
    }

    /// Compatibility alias that ignores `app` and always returns
    /// `install_root/AetherData` (unified).
    pub fn data_root_for_app(_app: &tauri::AppHandle) -> PathBuf {
        Self::data_root()
    }

    /// External tools directory — lives next to the exe (read-only, bundled).
    pub fn external_tools_dir() -> PathBuf {
        Self::install_root().join("ExternalTools")
    }

    pub fn steamless_dir() -> PathBuf {
        Self::external_tools_dir().join("Steamless")
    }

    /// UCOnline2 bundle directory (Steamworks emulator + plugins).
    pub fn uco2_dir() -> PathBuf {
        Self::external_tools_dir().join("UCOnline2")
    }

    /// Ludusavi sidecar directory (`ExternalTools/Ludusavi`).
    pub fn ludusavi_dir() -> PathBuf {
        Self::external_tools_dir().join("Ludusavi")
    }

    /// rclone sidecar directory (`ExternalTools/Rclone`).
    pub fn rclone_dir() -> PathBuf {
        Self::external_tools_dir().join("Rclone")
    }

    /// Cloud saves data root (`<AetherData>/cloud`).
    pub fn cloud_dir() -> PathBuf {
        Self::data_root().join("cloud")
    }

    /// Isolated Ludusavi configuration directory (`<AetherData>/cloud/ludusavi`).
    pub fn cloud_ludusavi_config_dir() -> PathBuf {
        Self::cloud_dir().join("ludusavi")
    }

    /// Isolated rclone configuration file (`<AetherData>/cloud/rclone/rclone.conf`).
    pub fn cloud_rclone_config_path() -> PathBuf {
        Self::cloud_dir().join("rclone").join("rclone.conf")
    }

    /// Cloud staging root (`<AetherData>/cloud/staging`).
    pub fn cloud_staging_dir() -> PathBuf {
        Self::cloud_dir().join("staging")
    }

    pub fn config_dir() -> PathBuf {
        Self::data_root().join("config")
    }

    /// State directory (uc_online2.json and other application states).
    pub fn state_dir() -> PathBuf {
        Self::data_root().join("state")
    }

    /// Per-game backup root (`<AetherData>/backup`).
    pub fn backup_root() -> PathBuf {
        Self::data_root().join("backup")
    }

    /// Per-game unified savegame backup directory (`<AetherData>/backup/<app_id>/saves`).
    pub fn backup_app_saves_dir(app_id: u32) -> PathBuf {
        Self::backup_root().join(app_id.to_string()).join("saves")
    }

    /// Per-game pre-restore safety snapshot directory (`<AetherData>/backup/<app_id>/saves/safety`).
    pub fn backup_app_safety_dir(app_id: u32) -> PathBuf {
        Self::backup_app_saves_dir(app_id).join("safety")
    }

    pub fn temp_dir() -> PathBuf {
        Self::data_root().join("temp")
    }
}
