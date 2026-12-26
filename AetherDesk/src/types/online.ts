// Mirror types of the Rust online commands (serde rename_all = camelCase).

export type EngineKind = 'unity' | 'unreal' | 'generic';
export type ArchKind = 'x64' | 'x86';
export type PhotonFlavorKind = 'none' | 'realtime' | 'fusion' | 'bolt';
export type OnlineStateKind = 'not_configured' | 'enabled' | 'broken';

export interface OnlineBackendReport {
  photon: PhotonFlavorKind;
  photonRealtime?: boolean;
  photonFusion?: boolean;
  photonBolt?: boolean;
  photonVoice: boolean;
  eos: boolean;
  playfab: boolean;
  coherence: boolean;
}

export interface OnlineConflict {
  kind: string;
  path: string;
}

export interface OnlineDetectionReport {
  gameRoot: string;
  engine: EngineKind;
  arch: ArchKind;
  gameExe: string | null;
  unityDataDir: string | null;
  steamApiDir: string | null;
  steamApiPaths?: string[];
  x86SteamApiPaths?: string[];
  iniDir: string;
  overlayProxyName?: string | null;
  backends: OnlineBackendReport;
  conflicts: OnlineConflict[];
  steamlessApplied: boolean;
  steamstubDetected: boolean;
  warnings: string[];
}

export interface OnlinePrerequisites {
  bundleOk: boolean;
  bundleVersion: string | null;
  steamApiDirWritable: boolean;
  errors: string[];
}

export interface OnlineRecord {
  appId: number;
  enabledAt: number;
  bundleVersion: string | null;
  ogAppId: number;
  spoofAppId: number;
  iniPath: string;
  steamApiPath: string;
  steamApiPaths?: string[];
  x86SteamApiPaths?: string[];
  arch: ArchKind;
  backendsDeployed: string[];
  backupDir: string;
  overlayProxyPath: string | null;
}

export interface OnlinePlan {
  detection: OnlineDetectionReport;
  prerequisites: OnlinePrerequisites;
  current: OnlineRecord | null;
  notices: string[];
}

export interface OnlineStatus {
  state: OnlineStateKind;
  record: OnlineRecord | null;
}

export interface OnlineActionResult {
  success: boolean;
  message: string;
  record: OnlineRecord | null;
  /** Journal-less Disable needs an explicit confirmation before cleanup. */
  confirmationRequired?: boolean;
  /** Post-action notice (e.g. verify game file integrity after a cleanup). */
  warning?: string | null;
}

export interface OnlineEnableRequest {
  ogAppId: number;
  spoofAppId: number;
  verboseLog: boolean;
  forceOwnership: boolean;
  passthroughTicket: boolean;
  emulateTicket: boolean;
  warnOverlayDisabled: boolean;
  sdr: boolean;
  loadOverlay: boolean;
  logOverlay: boolean;
  getStubbedLol: boolean;
  inventoryAutoGrant: boolean;
  realAppIdEnv: boolean;
  realFriendGame: boolean;
  localSaves: boolean;
  client: string;
  unlockAllDlc: boolean;
  manualDlc: string;
  loadDllsEarly: boolean | null;
  requireSteam: boolean;
  deployPhoton: boolean;
  photon: {
    realtimeGuid: string;
    voiceGuid: string;
    fusionGuid: string;
    keepGameApp: boolean;
    nickname: string;
    verboseLog: boolean;
  };
  eos: {
    productId: string;
    sandboxId: string;
    deploymentId: string;
    clientId: string;
    clientSecret: string;
    keepGameApp: boolean;
    noPresence: boolean;
    anonAuth: boolean;
    steamAccounts: boolean;
    verboseLog: boolean;
    displayName: string;
  };
  playfab: {
    titleId: string;
    useShared: boolean;
    keepGameTitle: boolean;
    verboseLog: boolean;
  };
  coherence: {
    runtimeKey: string;
    useShared: boolean;
    projectId: string;
    launchReplicationServer: boolean;
  };
  deployEosCustom: boolean;
  deployOverlayProxy: boolean;
}

export const emptyRequest = (ogAppId: number): OnlineEnableRequest => ({
  ogAppId,
  spoofAppId: 480,
  verboseLog: false,
  forceOwnership: true,
  passthroughTicket: false,
  emulateTicket: false,
  warnOverlayDisabled: false,
  sdr: false,
  loadOverlay: false,
  logOverlay: false,
  getStubbedLol: false,
  inventoryAutoGrant: false,
  realAppIdEnv: false,
  realFriendGame: false,
  localSaves: true,
  client: '',
  unlockAllDlc: true,
  manualDlc: '',
  loadDllsEarly: null,
  requireSteam: true,
  deployPhoton: false,
  photon: {
    realtimeGuid: '',
    voiceGuid: '',
    fusionGuid: '',
    keepGameApp: false,
    nickname: '',
    verboseLog: false,
  },
  eos: {
    productId: '',
    sandboxId: '',
    deploymentId: '',
    clientId: '',
    clientSecret: '',
    keepGameApp: false,
    noPresence: false,
    anonAuth: false,
    steamAccounts: false,
    verboseLog: false,
    displayName: '',
  },
  playfab: {
    titleId: '',
    useShared: false,
    keepGameTitle: false,
    verboseLog: false,
  },
  coherence: {
    runtimeKey: '',
    useShared: false,
    projectId: '',
    launchReplicationServer: false,
  },
  deployEosCustom: false,
  deployOverlayProxy: true,
});

/** Enforces the UCO2 flags managed by Aether (mirrors Rust `with_aether_managed_locks`). */
export const applyAetherManagedLocks = (request: OnlineEnableRequest): OnlineEnableRequest => ({
  ...request,
  localSaves: true,
  forceOwnership: true,
  requireSteam: true,
  loadOverlay: false,
  getStubbedLol: false,
  sdr: false,
});

export const engineLabel = (engine: EngineKind): string => {
  switch (engine) {
    case 'unity':
      return 'Unity';
    case 'unreal':
      return 'Unreal';
    default:
      return 'Generic';
  }
};

const photonFlavorLabel = (flavor: PhotonFlavorKind): string => {
  switch (flavor) {
    case 'fusion':
      return 'Fusion';
    case 'bolt':
      return 'Bolt';
    default:
      return 'Realtime';
  }
};

export const backendChips = (backends: OnlineBackendReport): string[] => {
  const chips: string[] = [];
  if (backends.photon !== 'none') {
    chips.push(`Photon ${photonFlavorLabel(backends.photon)}${backends.photonVoice ? ' + Voice' : ''}`);
  }
  if (backends.eos) chips.push('EOS');
  if (backends.playfab) chips.push('PlayFab');
  if (backends.coherence) chips.push('coherence');
  if (chips.length === 0) chips.push('Steam P2P');
  return chips;
};

export const conflictLabel = (kind: string): string => {
  switch (kind) {
    case 'coldClientLoader':
      return 'ColdClientLoader';
    case 'steamFix':
      return 'SteamFix';
    case 'ofme':
      return 'OFME (online-fix.me)';
    case 'namedFixFile':
      return 'Fix file (winmm/...)';
    case 'proxyDll':
      return 'Proxy DLL';
    default:
      return kind;
  }
};

// Presence (aethercore.toml [presence]) — Desk <-> DLL contract.

/**
 * Domain token written in `aethercore.toml` as `[presence] default_mode`
 * and as array names (`showonline_apps`, `aetheronline_apps`, `exclude_apps`).
 *
 * AetherDLL also reads it (`AetherCore/core/Settings.cpp`): the all-lowercase
 * spelling is deliberate and must NOT be normalized to `showOnline`.
 * See `docs/shared_contracts.md` §7.
 */

/**
 * A game's effective presence mode, as resolved by the ONLINE popup.
 * `'none'` covers both the explicit opt-out (`exclude_apps`) and the absence
 * of any marker under a `none` default policy.
 */
export type AppPresenceMode = 'none' | 'showonline' | 'aetheronline';

/** Popup options: the three modes plus the UCO2 panel (not a presence mode
 *  but a separate pipeline, and it requires `none`). */
export type OnlineOptionKey = AppPresenceMode | 'uco2';

/**
 * IPC argument types for the presence commands.
 *
 * Keys are exactly what Tauri 2 accepts: the proc-macro converts the Rust
 * parameter to lowerCamelCase, and the payload lookup uses that key with no
 * snake_case fallback (`tauri 2.11.5`, `ipc/command.rs`). Declaring the shapes
 * here, instead of inline in the `invoke` calls, prevents writing
 * `{ showonline }` when the backend expects `{ showOnline }`.
 *
 * **`type`, not `interface`**: `invoke()` takes `InvokeArgs = Record<string,
 * unknown> | ...`, and an `interface` has no implicit index signature → not
 * assignable (TS2345). General rule for every IPC argument contract here.
 */
export type PresenceToggleArgs = {
  appId: number;
  enabled: boolean;
};

/** `set_presence_default_mode(show_online: bool)` → key `showOnline`. */
export type SetPresenceDefaultModeArgs = {
  showOnline: boolean;
};
