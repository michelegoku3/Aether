/**
 * Tauri event names and payloads for Library/runtime pushes from the backend.
 * Keeping the public contract here prevents TSX consumers from hardcoding
 * strings and makes the Rust/WebView boundary explicit.
 */

export type LuaLibraryChangeOrigin = 'store' | 'local' | 'library-action' | 'versioning' | 'filesystem' | 'settings';

/**
 * The backend emits this only when the observable Lua-library state has been
 * invalidated. It is deliberately not a partial game list: consumers must run
 * the same full scan as the Library Refresh button.
 */
export interface LuaLibraryChange {
  revision: number;
  origin: LuaLibraryChangeOrigin;
  scope: 'full-library';
  appIds: number[];
}

export const LUA_LIBRARY_EVENT = 'library://lua-changed';

/**
 * Emitted after "Clear AetherDesk caches" drops the process-lifetime caches.
 * Consumers re-read their data instead of trusting what is already on screen.
 */
export const CACHE_CLEARED_EVENT = 'cache://cleared';

/**
 * Emitted on every Steam runtime-state transition (running <-> stopped),
 * from `core/steam_monitor.rs`. Drives the Sidebar Start/Restart label.
 */
export const STEAM_RUNTIME_EVENT = 'steam://runtime-state';

/**
 * Emitted by `commands/versioning.rs` while a build is being applied (step
 * 5→95). Payload uses camelCase (serde rename_all = "camelCase").
 */
export const VERSIONING_PROGRESS_EVENT = 'versioning://progress';

export interface VersioningProgress {
  appId: number;
  buildId: number;
  step: number; // 0..100
  message: string;
}

/**
 * Emitted by `application/acquisition/registry.rs` on every state machine
 * transition for Store downloads, version switches, and manifest repairs.
 */
export const ACQUISITION_STATE_EVENT = 'acquisition://state';

export type AcquisitionKind = 'store-latest' | 'store-specific' | 'version-manual' | 'version-auto' | 'manifest-repair';

export type AcquisitionProvider = 'hubcap' | 'luatools' | 'ryuu' | 'depotbox';

export type AcquisitionPhase =
  | 'acquiring-lock'
  | 'resolving-source'
  | 'downloading-package'
  | 'completing-manifests'
  | 'preparing-commit'
  | 'committing'
  | 'post-commit'
  | 'completed'
  | 'cancelled'
  | 'failed';

export interface AcquisitionSnapshot {
  jobId: number;
  seq: number;
  appId: number;
  kind: AcquisitionKind;
  provider?: AcquisitionProvider;
  phase: AcquisitionPhase;
  progress: number; // 0..100
  message: string;
  cancellable: boolean;
  error?: string;
}

export const isAcquisitionTerminal = (phase: AcquisitionPhase): boolean =>
  phase === 'completed' || phase === 'cancelled' || phase === 'failed';
