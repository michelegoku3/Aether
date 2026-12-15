import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import {
  cloudBackupGame,
  cloudCancelAuth,
  cloudConfigureProvider,
  cloudGetStatus,
  cloudListSafetyBackups,
  cloudRestoreGame,
  cloudRestoreSafetyBackup,
  cloudSyncAll,
  cloudTestConnection,
} from './cloudApi';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

const mockedInvoke = vi.mocked(invoke);

describe('cloudApi', () => {
  beforeEach(() => {
    mockedInvoke.mockReset();
    mockedInvoke.mockResolvedValue(undefined);
  });

  it('invokes zero-argument cloud commands without payload', async () => {
    await cloudGetStatus();
    await cloudCancelAuth();
    await cloudTestConnection();
    await cloudSyncAll();

    expect(mockedInvoke).toHaveBeenNthCalledWith(1, 'cloud_get_status');
    expect(mockedInvoke).toHaveBeenNthCalledWith(2, 'cloud_cancel_auth');
    expect(mockedInvoke).toHaveBeenNthCalledWith(3, 'cloud_test_connection');
    expect(mockedInvoke).toHaveBeenNthCalledWith(4, 'cloud_sync_all');
  });

  it('sends lowerCamelCase wire keys for parameterized commands', async () => {
    await cloudConfigureProvider({
      config: { provider: 'local', path: 'D:/Backups' },
      remoteName: 'aether-cloud',
      remotePath: 'AetherCloud',
    });
    expect(mockedInvoke).toHaveBeenCalledWith('cloud_configure_provider', {
      config: { provider: 'local', path: 'D:/Backups' },
      remoteName: 'aether-cloud',
      remotePath: 'AetherCloud',
    });

    await cloudBackupGame(620);
    expect(mockedInvoke).toHaveBeenCalledWith('cloud_backup_game', {
      appId: 620,
      scopeOverride: null,
    });

    await cloudRestoreGame({
      appId: 620,
      allowSteamKill: true,
      conflictResolution: 'useRemote',
    });
    expect(mockedInvoke).toHaveBeenCalledWith('cloud_restore_game', {
      appId: 620,
      allowSteamKill: true,
      conflictResolution: 'useRemote',
      scopeOverride: null,
    });

    await cloudListSafetyBackups(620);
    expect(mockedInvoke).toHaveBeenCalledWith('cloud_list_safety_backups', { appId: 620 });

    await cloudRestoreSafetyBackup({
      appId: 620,
      snapshotId: 'snap-1',
      allowSteamKill: false,
    });
    expect(mockedInvoke).toHaveBeenCalledWith('cloud_restore_safety_backup', {
      appId: 620,
      snapshotId: 'snap-1',
      allowSteamKill: false,
    });
  });
});
