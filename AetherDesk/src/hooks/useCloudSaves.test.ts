import { act, renderHook, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { listen } from '@tauri-apps/api/event';
import { useCloudSaves } from './useCloudSaves';
import * as cloudApi from '../util/cloudApi';
import { CLOUD_TRANSFER_PROGRESS_EVENT, type CloudTransferProgress } from '../types/cloud';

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
});
