import { invoke } from '@tauri-apps/api/core';
import type {
  BackupArchiveReport,
  BackupGameEntry,
  CloudConfigureProviderArgs,
  CloudRestoreGameArgs,
  CloudRestoreSafetyBackupArgs,
  CloudSmartSyncGameArgs,
  CloudStatusSnapshot,
  CloudSyncScopeOverride,
  RemoteAppStatus,
  SafetyBackupInfo,
  SyncRunResult,
} from '../types/cloud';

export function cloudGetStatus(): Promise<CloudStatusSnapshot> {
  return invoke<CloudStatusSnapshot>('cloud_get_status');
}

export function cloudConfigureProvider(args: CloudConfigureProviderArgs): Promise<CloudStatusSnapshot> {
  return invoke<CloudStatusSnapshot>('cloud_configure_provider', {
    config: args.config,
    remoteName: args.remoteName ?? null,
    remotePath: args.remotePath ?? null,
  });
}

export function cloudCancelAuth(): Promise<boolean> {
  return invoke<boolean>('cloud_cancel_auth');
}

export function cloudCancelSync(): Promise<boolean> {
  return invoke<boolean>('cloud_cancel_sync');
}

export function cloudTestConnection(): Promise<boolean> {
  return invoke<boolean>('cloud_test_connection');
}

export function cloudDisconnectProvider(): Promise<CloudStatusSnapshot> {
  return invoke<CloudStatusSnapshot>('cloud_disconnect_provider');
}

export function cloudOpenBackupRoot(): Promise<void> {
  return invoke<void>('cloud_open_backup_root');
}

export function cloudExportBackupArchive(): Promise<BackupArchiveReport | null> {
  return invoke<BackupArchiveReport | null>('cloud_export_backup_archive');
}

export function cloudImportBackupArchive(): Promise<BackupArchiveReport | null> {
  return invoke<BackupArchiveReport | null>('cloud_import_backup_archive');
}

export function cloudBackupGame(appId: number, scopeOverride?: CloudSyncScopeOverride | null): Promise<SyncRunResult> {
  return invoke<SyncRunResult>('cloud_backup_game', {
    appId,
    scopeOverride: scopeOverride ?? null,
  });
}

export function cloudRestoreGame(args: CloudRestoreGameArgs): Promise<SyncRunResult> {
  return invoke<SyncRunResult>('cloud_restore_game', {
    appId: args.appId,
    allowSteamKill: args.allowSteamKill,
    conflictResolution: args.conflictResolution ?? null,
    scopeOverride: args.scopeOverride ?? null,
  });
}

export function cloudSyncAll(): Promise<SyncRunResult[]> {
  return invoke<SyncRunResult[]>('cloud_sync_all');
}

export function cloudFetchRemoteStatus(): Promise<RemoteAppStatus[]> {
  return invoke<RemoteAppStatus[]>('cloud_fetch_remote_status');
}

export function cloudSmartSyncGame(args: CloudSmartSyncGameArgs): Promise<SyncRunResult> {
  return invoke<SyncRunResult>('cloud_smart_sync_game', {
    appId: args.appId,
    allowSteamKill: args.allowSteamKill,
    scopeOverride: args.scopeOverride ?? null,
  });
}

export function cloudListBackupGames(): Promise<BackupGameEntry[]> {
  return invoke<BackupGameEntry[]>('cloud_list_backup_games');
}

export function cloudSetCustomSavePaths(appId: number, paths: string[]): Promise<string[]> {
  return invoke<string[]>('cloud_set_custom_save_paths', { appId, paths });
}

export function cloudSetGameExcluded(appId: number, excluded: boolean, deleteBackup: boolean): Promise<void> {
  return invoke<void>('cloud_set_game_excluded', { appId, excluded, deleteBackup });
}

export function cloudPickSaveFolder(): Promise<string | null> {
  return invoke<string | null>('cloud_pick_save_folder');
}

export function cloudOpenSaveFolder(appId: number): Promise<void> {
  return invoke<void>('cloud_open_save_folder', { appId });
}

export function cloudListSafetyBackups(appId: number): Promise<SafetyBackupInfo[]> {
  return invoke<SafetyBackupInfo[]>('cloud_list_safety_backups', { appId });
}

export function cloudRestoreSafetyBackup(args: CloudRestoreSafetyBackupArgs): Promise<void> {
  return invoke<void>('cloud_restore_safety_backup', {
    appId: args.appId,
    snapshotId: args.snapshotId,
    allowSteamKill: args.allowSteamKill,
  });
}
