import { act, renderHook, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { listen } from '@tauri-apps/api/event';
import { useCloudSaves } from './useCloudSaves';
import * as cloudApi from '../util/cloudApi';
import { CLOUD_TRANSFER_PROGRESS_EVENT, type CloudTransferProgress, type RemoteAppStatus } from '../types/cloud';

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(),
}));

describe('useCloudSaves', () => {
  let progressHandler: ((event: { payload: CloudTransferProgress }) => void) | null = null;

  beforeEach(() => {
    vi.restoreAllMocks();
    progressHandler = null;
    vi.mocked(listen).mockImplementation(async (eventName, cb) => {
      if (eventName === CLOUD_TRANSFER_PROGRESS_EVENT) {
        progressHandler = cb as (event: { payload: CloudTransferProgress }) => void;
      }
      return () => {};
    });
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue({
      setupState: 'ready',
      enabled: true,
      autoSyncOnExit: true,
      provider: 'drive',
      remoteName: 'aether-cloud',
      remotePath: 'AetherCloud',
      machineId: 'pc-1',
      ludusavi: {
        toolId: 'ludusavi',
        displayName: 'Ludusavi',
        state: 'ready',
        installedVersion: 'v0.31.0',
        requiredVersion: 'v0.31.0',
        downloadSizeBytes: 100,
      },
      rclone: {
        toolId: 'rclone',
        displayName: 'rclone',
        state: 'ready',
        installedVersion: 'v1.76.1',
        requiredVersion: 'v1.76.1',
        downloadSizeBytes: 100,
      },
      apps: [],
    });
  });

  it('prompts Steam close on STEAM_RUNNING and retries with allowSteamKill=true', async () => {
    const restoreSpy = vi
      .spyOn(cloudApi, 'cloudRestoreGame')
      .mockRejectedValueOnce(new Error('STEAM_RUNNING: Close Steam first'))
      .mockResolvedValueOnce({
        appId: 620,
        phase: 'synced',
        direction: 'restore',
        conflict: null,
        syncedAt: 1_700_000_000,
        message: 'Cloud restore completed.',
      });

    const { result } = renderHook(() => useCloudSaves());
    await waitFor(() => expect(result.current.status?.setupState).toBe('ready'));

    await act(async () => {
      await result.current.restoreGame(620);
    });

    expect(result.current.pendingSteamClose).toEqual({
      kind: 'restore',
      appId: 620,
      conflictResolution: null,
      scopeOverride: null,
    });

    await act(async () => {
      await result.current.confirmSteamClose();
    });

    expect(restoreSpy).toHaveBeenNthCalledWith(1, {
      appId: 620,
      allowSteamKill: false,
      conflictResolution: null,
      scopeOverride: null,
    });
    expect(restoreSpy).toHaveBeenNthCalledWith(2, {
      appId: 620,
      allowSteamKill: true,
      conflictResolution: null,
      scopeOverride: null,
    });
    expect(result.current.pendingSteamClose).toBeNull();
  });

  it('updates live transfer progress from Tauri events', async () => {
    const { result } = renderHook(() => useCloudSaves());
    await waitFor(() => expect(progressHandler).not.toBeNull());

    act(() => {
      progressHandler?.({
        payload: {
          appId: 620,
          transferredBytes: 512,
          totalBytes: 1024,
          speedBps: 256,
          etaSecs: 2,
          currentFile: 'save.zip',
        },
      });
    });

    expect(result.current.progress?.transferredBytes).toBe(512);
    expect(result.current.progress?.currentFile).toBe('save.zip');
  });

  it('clears conflict and tracks resolvingConflictChoice when STEAM_RUNNING interrupts resolution', async () => {
    let rejectRestore: ((err: Error) => void) | null = null;
    vi.spyOn(cloudApi, 'cloudRestoreGame').mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectRestore = reject;
        })
    );

    const { result } = renderHook(() => useCloudSaves());
    await waitFor(() => expect(result.current.status?.setupState).toBe('ready'));

    act(() => {
      result.current.openConflict({
        appId: 620,
        localSha256: 'aaaa',
        localUpdatedAt: 100,
        localMachineId: 'pc-1',
        remoteSha256: 'bbbb',
        remoteUpdatedAt: 200,
        remoteMachineId: 'pc-2',
      });
    });

    let resolvePromise: Promise<unknown> | null = null;
    act(() => {
      resolvePromise = result.current.resolveConflict('useRemote');
    });

    expect(result.current.resolvingConflictChoice).toBe('useRemote');

    await act(async () => {
      rejectRestore?.(new Error('STEAM_RUNNING: Close Steam first'));
      await resolvePromise;
    });

    expect(result.current.resolvingConflictChoice).toBeNull();
    expect(result.current.conflict).toBeNull();
    expect(result.current.pendingSteamClose).toEqual({
      kind: 'restore',
      appId: 620,
      conflictResolution: 'useRemote',
      scopeOverride: null,
    });
  });

  it('clears checkingCloud when backup completes while refreshRemoteStatus is in flight', async () => {
    let resolveRemoteStatus: ((items: RemoteAppStatus[]) => void) | null = null;
    vi.spyOn(cloudApi, 'cloudFetchRemoteStatus').mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveRemoteStatus = resolve;
        })
    );
    vi.spyOn(cloudApi, 'cloudBackupGame').mockResolvedValueOnce({
      appId: 620,
      phase: 'synced',
      direction: 'backup',
      savesSynced: true,
      conflict: null,
      syncedAt: 1_700_000_100,
      message: 'Cloud backup completed.',
    });

    const { result } = renderHook(() => useCloudSaves());
    await waitFor(() => expect(result.current.status?.setupState).toBe('ready'));

    let refreshPromise: Promise<unknown> | null = null;
    act(() => {
      refreshPromise = result.current.refreshRemoteStatus();
    });
    expect(result.current.checkingCloud).toBe(true);

    // Completing a backup bumps the remote status epoch optimistically while
    // refreshRemoteStatus is still in flight.
    await act(async () => {
      await result.current.backupGame(620);
    });
    expect(result.current.remoteStatusByApp[620]?.status).toBe('upToDate');

    // When the stale refreshRemoteStatus resolves, it must discard its stale
    // payload AND still reset checkingCloud back to false.
    await act(async () => {
      resolveRemoteStatus?.([
        {
          appId: 620,
          status: 'cloudNewer',
          remoteUpdatedAt: 1_700_000_000,
          remoteMachineName: 'pc-2',
          remoteMachineId: 'pc-2',
          remoteFileCount: 1,
          remoteTotalBytes: 100,
          remoteSha256: 'stale',
        },
      ]);
      await refreshPromise;
    });

    expect(result.current.checkingCloud).toBe(false);
    expect(result.current.remoteStatusByApp[620]?.status).toBe('upToDate');
    expect(result.current.remoteStatusByApp[620]?.remoteUpdatedAt).toBe(1_700_000_100);
  });
});
