//! Explicit state definitions and transition matrix for game/manifest acquisitions.

use serde::Serialize;

/// Tauri event name carrying every state transition snapshot to the UI.
pub const ACQUISITION_STATE_EVENT: &str = "acquisition://state";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AcquisitionKind {
    StoreLatest,
    StoreSpecific,
    VersionManual,
    VersionAuto,
    ManifestRepair,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AcquisitionProvider {
    Hubcap,
    #[serde(rename = "luatools")]
    LuaTools,
    Ryuu,
    #[serde(rename = "depotbox")]
    DepotBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AcquisitionPhase {
    AcquiringLock,
    ResolvingSource,
    DownloadingPackage,
    CompletingManifests,
    PreparingCommit,
    Committing,
    PostCommit,
    Completed,
    Cancelled,
    Failed,
}

impl AcquisitionPhase {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }

    /// Cancellation is permitted only before disk commit begins.
    /// Entering `Committing` is the point of no return so atomic file renames
    /// are never torn mid-transaction.
    pub const fn is_cancellable(self) -> bool {
        matches!(
            self,
            Self::AcquiringLock
                | Self::ResolvingSource
                | Self::DownloadingPackage
                | Self::CompletingManifests
                | Self::PreparingCommit
        )
    }

    pub const fn default_progress(self) -> u8 {
        match self {
            Self::AcquiringLock => 5,
            Self::ResolvingSource => 15,
            Self::DownloadingPackage => 35,
            Self::CompletingManifests => 60,
            Self::PreparingCommit => 78,
            Self::Committing => 88,
            Self::PostCommit => 95,
            Self::Completed => 100,
            Self::Cancelled | Self::Failed => 0,
        }
    }

    /// Strict forward transition table. Terminal states cannot transition,
    /// `Committing`/`PostCommit` cannot be cancelled, and phases never move
    /// backwards.
    pub const fn can_transition(self, next: Self) -> bool {
        if self.is_terminal() {
            return false;
        }
        if matches!(next, Self::Failed) {
            return true;
        }
        if matches!(next, Self::Cancelled) {
            return self.is_cancellable();
        }
        match self {
            Self::AcquiringLock => matches!(
                next,
                Self::ResolvingSource
                    | Self::DownloadingPackage
                    | Self::CompletingManifests
                    | Self::PreparingCommit
            ),
            Self::ResolvingSource => matches!(
                next,
                Self::DownloadingPackage | Self::CompletingManifests | Self::PreparingCommit
            ),
            Self::DownloadingPackage => {
                matches!(next, Self::CompletingManifests | Self::PreparingCommit)
            }
            Self::CompletingManifests => matches!(next, Self::PreparingCommit | Self::Completed),
            Self::PreparingCommit => matches!(next, Self::Committing | Self::Completed),
            Self::Committing => matches!(next, Self::PostCommit | Self::Completed),
            Self::PostCommit => matches!(next, Self::Completed),
            Self::Completed | Self::Cancelled | Self::Failed => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcquisitionSnapshot {
    pub job_id: u64,
    pub seq: u64,
    pub app_id: u32,
    pub kind: AcquisitionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<AcquisitionProvider>,
    pub phase: AcquisitionPhase,
    pub progress: u8,
    pub message: String,
    pub cancellable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
