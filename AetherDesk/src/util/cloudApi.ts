import { invoke } from '@tauri-apps/api/core';
import type {
  CloudConfigureProviderArgs,
  CloudRestoreGameArgs,
  CloudRestoreSafetyBackupArgs,
  CloudStatusSnapshot,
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

export function cloudBackupGame(appId: number): Promise<SyncRunResult> {
  return invoke<SyncRunResult>('cloud_backup_game', { appId });
}

export function cloudRestoreGame(args: CloudRestoreGameArgs): Promise<SyncRunResult> {
  return invoke<SyncRunResult>('cloud_restore_game', {
    appId: args.appId,
    allowSteamKill: args.allowSteamKill,
    conflictResolution: args.conflictResolution ?? null,
  });
}

export function cloudSyncAll(): Promise<SyncRunResult[]> {
  return invoke<SyncRunResult[]>('cloud_sync_all');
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
