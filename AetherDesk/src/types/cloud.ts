import type { ExternalToolStatus } from './externalTools';

export type CloudSetupState = 'toolsMissing' | 'toolsCorrupted' | 'providerUnconfigured' | 'ready';

export type CloudSyncDirection = 'backup' | 'restore';

export type CloudSyncStatus = 'upToDate' | 'cloudNewer' | 'localOnly' | 'conflict' | 'unknown';

export interface RemoteAppStatus {
  appId: number;
  status: CloudSyncStatus;
  remoteUpdatedAt: number | null;
  remoteMachineName: string | null;
  remoteMachineId: string | null;
  remoteFileCount: number | null;
  remoteTotalBytes: number | null;
  remoteSha256: string | null;
  remoteGameName?: string | null;
  hasRemoteArtifacts?: boolean;
  remoteAetherSha256?: string | null;
}

export type CloudConflictResolution = 'keepLocal' | 'useRemote';

export type SavePathSource = 'custom' | 'ludusavi' | 'steamUfs' | 'none';

export interface CloudSyncScopeOverride {
  includeSaves: boolean;
  includeAchievements: boolean;
  includePlaytime: boolean;
  includeLuaManifests: boolean;
}

export type AppSyncPhase =
  | 'idle'
  | 'checkingGuards'
  | 'blockedGameRunning'
  | 'blockedSteamRunning'
  | 'safetySnapshot'
  | 'preparingLocal'
  | 'checkingConflict'
  | 'conflict'
  | 'transferring'
  | 'applyingLocal'
  | 'synced'
  | 'failed';

export type CloudProviderId = 'drive' | 'oneDrive' | 'dropbox' | 's3' | 'webdav' | 'local';

export type CloudProviderConfig =
  | { provider: 'drive'; clientId?: string; clientSecret?: string }
  | { provider: 'oneDrive' }
  | { provider: 'dropbox' }
  | {
      provider: 's3';
      endpoint: string;
      region?: string | null;
      access_key_id: string;
      secret_access_key: string;
      bucket: string;
    }
  | {
      provider: 'webdav';
      url: string;
      vendor?: string | null;
      user: string;
      pass: string;
    }
  | {
      provider: 'local';
      path: string;
    };

export interface CloudConflictInfo {
  appId: number;
  localSha256: string;
  localUpdatedAt: number;
  localMachineId: string;
  remoteSha256: string;
  remoteUpdatedAt: number;
  remoteMachineId: string;
  localMachineName?: string | null;
  localFileCount?: number | null;
  localTotalBytes?: number | null;
  remoteMachineName?: string | null;
  remoteFileCount?: number | null;
  remoteTotalBytes?: number | null;
}

export interface AppCloudState {
  appId: number;
  ludusaviGameName: string | null;
  lastSyncedSha: string | null;
  lastSyncedAetherSha?: string | null;
  lastSyncedAt: number | null;
  lastDirection: CloudSyncDirection | null;
  pendingConflict: CloudConflictInfo | null;
  customSavePaths?: string[];
  saveSource?: SavePathSource | null;
  excluded?: boolean;
}

export interface BackupGameEntry {
  appId: number;
  name: string;
  saveSource: SavePathSource;
  resolvedPaths: string[];
  customSavePaths: string[];
  ludusaviGameName: string | null;
  lastSyncedAt: number | null;
  lastDirection: CloudSyncDirection | null;
  pendingConflict: CloudConflictInfo | null;
  hasLocalLua: boolean;
  hasLocalAchievements: boolean;
  localBackupBytes?: number | null;
  localBackupUpdatedAt?: number | null;
  imageUrl?: string | null;
  excluded?: boolean;
}

export interface BackupArchiveReport {
  path: string;
  fileCount: number;
  archiveBytes: number;
}

export interface CloudSyncBatchProgress {
  active: boolean;
  completed: number;
  total: number;
  currentAppId: number | null;
  currentStage: string;
  synced: number;
  conflicts: number;
  failed: number;
  cancelled: boolean;
}

export interface CloudStatusSnapshot {
  setupState: CloudSetupState;
  enabled: boolean;
  autoSyncOnExit: boolean;
  provider: string;
  remoteName: string;
  remotePath: string;
  machineId: string;
  ludusavi: ExternalToolStatus;
  rclone: ExternalToolStatus;
  apps: AppCloudState[];
  activeBatch?: CloudSyncBatchProgress | null;
}

export interface CloudTransferProgress {
  appId: number | null;
  transferredBytes: number;
  totalBytes: number;
  speedBps: number;
  etaSecs: number | null;
  currentFile: string | null;
}

export interface SyncRunResult {
  appId: number;
  phase: AppSyncPhase;
  direction: CloudSyncDirection;
  conflict: CloudConflictInfo | null;
  syncedAt: number | null;
  message: string;
  savesSynced?: boolean;
  artifactsSynced?: boolean;
  saveSource?: SavePathSource;
}

export interface SafetyBackupInfo {
  snapshotId: string;
  appId: number;
  createdAt: number;
  sizeBytes: number;
}

export const CLOUD_TRANSFER_PROGRESS_EVENT = 'cloud-transfer-progress';
export const CLOUD_SYNC_BATCH_PROGRESS_EVENT = 'cloud-sync-batch-progress';

export type CloudConfigureProviderArgs = {
  config: CloudProviderConfig;
  remoteName?: string | null;
  remotePath?: string | null;
};

export type CloudRestoreGameArgs = {
  appId: number;
  allowSteamKill: boolean;
  conflictResolution?: CloudConflictResolution | null;
  scopeOverride?: CloudSyncScopeOverride | null;
};

export type CloudSmartSyncGameArgs = {
  appId: number;
  allowSteamKill: boolean;
  scopeOverride?: CloudSyncScopeOverride | null;
};

export type CloudRestoreSafetyBackupArgs = {
  appId: number;
  snapshotId: string;
  allowSteamKill: boolean;
};
