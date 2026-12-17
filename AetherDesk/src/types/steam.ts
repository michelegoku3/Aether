/**
 * Result of the `repair_appinfo_cache` command: where the old cache was moved
 * and how large it was, so the UI can tell the user what to keep.
 */
export interface AppInfoRepair {
  backupPath: string;
  bytes: number;
}

/**
 * IPC payload for the commands that write into the Steam folder. `true` only
 * after the user accepted the "Close Steam?" popup: the backend then terminates
 * Steam before touching its files.
 */
export type SteamKillConsentArgs = {
  allowSteamKill: boolean;
};

export type SteamChannel = 'stable' | 'beta' | 'unknown';

export type SteamUpdateState =
  'unknown' | 'update-safe' | 'update-pending-review' | 'unblocked-waiting-for-update' | 'up-to-date' | 'local-ahead';

/**
 * IPC payload returned by `check_steam_client_update`: compares local Steam
 * build and channel against the manual approval gate in `MigoReleases`.
 */
export interface SteamUpdateAdvisory {
  state: SteamUpdateState;
  channel: SteamChannel;
  localBuild: number | null;
  latestBuild: number | null;
  approvedBuild: number | null;
  isBlocked: boolean;
  minDll: string | null;
  dllUpdateRecommended: boolean;
  updateAvailable: boolean;
  downgradeAvailable: boolean;
  downgradeTargetBuild: number | null;
}
