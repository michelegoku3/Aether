export type StatusType = 'info' | 'success' | 'warning' | 'error';

export interface StatusMessage {
  text: string;
  type: StatusType;
}

/**
 * AetherDLL install/version state, shared App → MainContent → AetherView.
 * Version is read by the backend from the PE version resource inside the
 * Steam-folder DLLs (no external versioning file).
 */
export interface DllStatusInfo {
  isInstalled: boolean;
  installedVersion: string;
  isSteamBlocked: boolean;
}

/** Update/sync flow currently executing inside the Aether tab. */
export type ActiveUpdateKind = 'desk-update' | 'desk-restore' | 'dll-update' | 'steam-update' | 'steam-downgrade';

/** IPC payload for `log_frontend_event` (`commands/logs.rs`). */
export type FrontendLogArgs = {
  level: 'debug' | 'info' | 'warn' | 'error';
  module: string;
  message: string;
};
