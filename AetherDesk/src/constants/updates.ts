/**
 * Emitted by `commands/aether_desk.rs` while a portable AetherDesk update is
 * downloaded and staged, so the AETHER panel can show what the updater is
 * doing instead of one static line.
 *
 * Payload uses camelCase (`#[serde(rename_all = "camelCase")]` on the Rust
 * side), the IPC convention of `docs/shared_contracts.md` §7.
 */
export const DESK_UPDATE_PROGRESS_EVENT = 'desk-update://progress';

/**
 * Phases in the order they occur. `looking-up` covers both the release lookup
 * and the "is it newer" gate, which are network calls too.
 */
export type DeskUpdatePhase = 'looking-up' | 'downloading' | 'extracting' | 'staging' | 'restarting';

export interface DeskUpdateProgress {
  phase: DeskUpdatePhase;
  /** Bytes written so far. Always 0 outside the download. */
  downloadedBytes: number;
  /** `Content-Length`, when the server sent one. */
  totalBytes: number | null;
}

/**
 * Emitted by `commands/aether_dll.rs` while AetherDLL is downloaded, verified,
 * and installed into the Steam directory.
 */
export const DLL_UPDATE_PROGRESS_EVENT = 'dll-update://progress';

export type DllUpdatePhase = 'looking-up' | 'downloading' | 'verifying' | 'installing';

export interface DllUpdateProgress {
  phase: DllUpdatePhase;
  /** Bytes written so far. Always 0 outside the download. */
  downloadedBytes: number;
  /** `Content-Length`, when the server sent one. */
  totalBytes: number | null;
}

export const STEAM_DOWNGRADE_PROGRESS_EVENT = 'steam-downgrade://progress';

export type SteamDowngradePhase =
  'fetching-manifest' | 'downloading' | 'closing-steam' | 'applying' | 'verifying' | 'restarting';

export interface SteamDowngradeProgress {
  phase: SteamDowngradePhase;
  completedPackages: number;
  totalPackages: number;
  targetBuild: number;
}
