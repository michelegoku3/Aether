import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { BackupView } from './BackupView';
import * as cloudApi from '../util/cloudApi';
import type { BackupGameEntry, CloudStatusSnapshot, RemoteAppStatus } from '../types/cloud';
import type { AppSettings } from '../hooks/useSettings';
import { toast } from '../ui/toastStore';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

const makeStatus = (
  ready: boolean,
  provider = ready ? 'drive' : '',
  overrides?: Partial<Pick<CloudStatusSnapshot, 'ludusavi' | 'rclone'>>
): CloudStatusSnapshot => {
  const ludusavi = overrides?.ludusavi ?? {
    toolId: 'ludusavi',
    displayName: 'Ludusavi',
    state: ready ? 'ready' : 'missing',
    installedVersion: ready ? 'v0.31.0' : null,
    requiredVersion: 'v0.31.0',
    downloadSizeBytes: 13_802_820,
  };
  const rclone = overrides?.rclone ?? {
    toolId: 'rclone',
    displayName: 'rclone',
    state: ready ? 'ready' : 'missing',
    installedVersion: ready ? 'v1.76.1' : null,
    requiredVersion: 'v1.76.1',
    downloadSizeBytes: 31_728_496,
  };
  const bothReady = ludusavi.state === 'ready' && rclone.state === 'ready';
  return {
    setupState: bothReady ? (provider ? 'ready' : 'providerUnconfigured') : 'toolsMissing',
    enabled: Boolean(provider),
    autoSyncOnExit: true,
    provider,
    remoteName: 'aether-cloud',
    remotePath: 'AetherCloud',
    machineId: 'pc-test',
    ludusavi,
    rclone,
    apps: [],
  };
};

const makeSettings = (overrides: Partial<AppSettings> = {}): AppSettings => ({
  hubcap_api_key: '',
  steam_path: 'C:/Steam',
  cloud_saves_enabled: false,
  cloud_provider: '',
  cloud_remote_name: 'aether-cloud',
  cloud_remote_path: 'AetherCloud',
  cloud_auto_sync_on_exit: true,
  cloud_include_saves: true,
  cloud_include_achievements: true,
  cloud_include_playtime: true,
  cloud_include_lua_manifests: true,
  ...overrides,
});

const sampleGames: BackupGameEntry[] = [
  {
    appId: 3618390,
    name: 'Gamblers Table',
    saveSource: 'steamUfs',
    resolvedPaths: ['C:/Users/Alice/AppData/LocalLow/Studio/Gamblers Table'],
    customSavePaths: [],
    ludusaviGameName: null,
    lastSyncedAt: 1700000000,
    lastDirection: 'backup',
    pendingConflict: null,
    hasLocalLua: true,
    hasLocalAchievements: false,
  },
  {
    appId: 620,
    name: 'Portal 2',
    saveSource: 'ludusavi',
    resolvedPaths: [],
    customSavePaths: [],
    ludusaviGameName: 'Portal 2',
    lastSyncedAt: null,
    lastDirection: null,
    pendingConflict: {
      appId: 620,
      localSha256: 'aaaa1111bbbb2222',
      localUpdatedAt: 1700000100,
      localMachineId: 'pc-a',
      localMachineName: 'DESKTOP-A',
      localFileCount: 2,
      localTotalBytes: 4096,
      remoteSha256: 'cccc3333dddd4444',
      remoteUpdatedAt: 1700000200,
      remoteMachineId: 'pc-b',
      remoteMachineName: 'LAPTOP-B',
      remoteFileCount: 4,
      remoteTotalBytes: 9420,
    },
    hasLocalLua: true,
    hasLocalAchievements: true,
  },
  {
    appId: 99999,
    name: 'Unknown Indie',
    saveSource: 'none',
    resolvedPaths: [],
    customSavePaths: [],
    ludusaviGameName: null,
    lastSyncedAt: null,
    lastDirection: null,
    pendingConflict: null,
    hasLocalLua: true,
    hasLocalAchievements: false,
  },
];

const sampleRemoteStatuses: RemoteAppStatus[] = [
  {
    appId: 3618390,
    status: 'cloudNewer',
    remoteUpdatedAt: Math.floor(Date.now() / 1000) - 600,
    remoteMachineName: 'DESKTOP-ROBERTO',
    remoteMachineId: 'pc-a',
    remoteFileCount: 4,
    remoteTotalBytes: 9420,
    remoteSha256: 'remote-sha-1',
  },
  {
    appId: 620,
    status: 'conflict',
    remoteUpdatedAt: Math.floor(Date.now() / 1000) - 300,
    remoteMachineName: 'LAPTOP-B',
    remoteMachineId: 'pc-b',
    remoteFileCount: 4,
    remoteTotalBytes: 9420,
    remoteSha256: 'cccc3333dddd4444',
  },
  {
    appId: 99999,
    status: 'localOnly',
    remoteUpdatedAt: null,
    remoteMachineName: null,
    remoteMachineId: null,
    remoteFileCount: null,
    remoteTotalBytes: null,
    remoteSha256: null,
  },
];

describe('BackupView', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.spyOn(cloudApi, 'cloudListBackupGames').mockResolvedValue([]);
    vi.spyOn(cloudApi, 'cloudFetchRemoteStatus').mockResolvedValue([]);
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      if (cmd === 'get_settings') return makeSettings();
      if (cmd === 'save_settings') return (args as { settings: AppSettings }).settings;
      if (cmd === 'install_external_tool') {
        const toolId = (args as { toolId: string }).toolId;
        return toolId === 'rclone' ? makeStatus(true).rclone : makeStatus(true).ludusavi;
      }
      return undefined;
    });
  });

  it('gates Backup behind ExternalToolInstallModal and chains Ludusavi then rclone seamlessly', async () => {
    let ludusaviReady = false;
    let rcloneReady = false;
    vi.spyOn(cloudApi, 'cloudGetStatus').mockImplementation(async () =>
      makeStatus(ludusaviReady && rcloneReady, '', {
        ludusavi: makeStatus(ludusaviReady).ludusavi,
        rclone: makeStatus(rcloneReady).rclone,
      })
    );
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      if (cmd === 'get_settings') return makeSettings();
      if (cmd === 'save_settings') return (args as { settings: AppSettings }).settings;
      if (cmd === 'install_external_tool') {
        const toolId = (args as { toolId: string }).toolId;
        if (toolId === 'ludusavi') {
          ludusaviReady = true;
          return makeStatus(true).ludusavi;
        }
        rcloneReady = true;
        return makeStatus(true).rclone;
      }
      return undefined;
    });

    render(<BackupView />);

    // Gate card is shown and tabs are hidden while tools are missing.
    const gateBtn = await screen.findByRole('button', { name: 'Install required tools' });
    expect(screen.queryByRole('tab', { name: 'Games' })).toBeNull();
    expect(screen.queryByRole('tab', { name: 'Setup' })).toBeNull();

    // First click opens ExternalToolInstallModal for Ludusavi.
    fireEvent.click(gateBtn);
    expect(await screen.findByText('Install Ludusavi')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Install' }));
    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith('install_external_tool', { toolId: 'ludusavi' });
    });

    // Closing the completed Ludusavi modal automatically prompts for rclone.
    expect(await screen.findByText('Ludusavi installed')).toBeTruthy();
    fireEvent.click(screen.getByText('Close'));
    const rcloneDialog = await screen.findByRole('dialog');
    expect(within(rcloneDialog).getByText('Install rclone')).toBeTruthy();

    fireEvent.click(within(rcloneDialog).getByRole('button', { name: 'Install' }));
    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith('install_external_tool', { toolId: 'rclone' });
    });

    // Closing the completed rclone modal unlocks Backup on the Setup tab (provider unconfigured).
    expect(await screen.findByText('rclone installed')).toBeTruthy();
    fireEvent.click(screen.getByText('Close'));
    expect(await screen.findByRole('tab', { name: 'Setup', selected: true })).toBeTruthy();
    expect(screen.getByRole('tab', { name: 'Games', selected: false })).toBeTruthy();
  });

  it('defaults to Games tab when ready, exposes Setup tab without redundant sections, and reveals Google Drive OAuth', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, 'onedrive'));
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === 'get_settings') return makeSettings({ cloud_provider: 'onedrive', cloud_saves_enabled: true });
      return undefined;
    });

    const { container } = render(<BackupView />);

    expect(await screen.findByRole('tab', { name: 'Games', selected: true })).toBeTruthy();
    expect(screen.queryByLabelText('Cloud provider')).toBeNull();
    expect(container.querySelector('.action-btn')).toBeNull();

    fireEvent.click(screen.getByRole('tab', { name: 'Setup' }));

    const select = (await screen.findByLabelText('Cloud provider')) as HTMLSelectElement;
    await waitFor(() => expect(select.value).toBe('oneDrive'));

    // Redundant Cloud Options / External Tools sections are gone.
    expect(screen.queryByLabelText('Enable Cloud Saves')).toBeNull();
    expect(screen.queryByText('External Tools')).toBeNull();
    expect(screen.getByLabelText('Auto-backup on game exit')).toBeTruthy();
    expect(screen.getByText('What to Sync')).toBeTruthy();

    fireEvent.change(select, { target: { value: 'drive' } });
    expect(screen.getByRole('button', { name: 'Connect Google Drive' })).toBeTruthy();

    // Advanced OAuth fields are collapsed behind a disclosure by default.
    const advancedBtn = screen.getByRole('button', { name: /Advanced: Custom OAuth/i });
    expect(screen.queryByLabelText('Google Drive Client ID')).toBeNull();

    fireEvent.click(advancedBtn);
    expect(screen.getByLabelText('Google Drive Client ID')).toBeTruthy();
    expect(screen.getByLabelText('Google Drive Client Secret')).toBeTruthy();
    expect(screen.getByRole('link', { name: /how to create a Google Drive Client ID/i })).toHaveAttribute(
      'href',
      'https://rclone.org/drive/#making-your-own-client-id'
    );
    expect(container.querySelector('.action-btn')).toBeNull();
  });

  it('suppresses red error toast when OAuth connect rejects with CANCELLED', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, ''));
    const toastSpy = vi.spyOn(toast, 'show');
    let rejectAuth!: (reason: unknown) => void;
    vi.spyOn(cloudApi, 'cloudConfigureProvider').mockImplementation(
      () =>
        new Promise((_resolve, reject) => {
          rejectAuth = reject;
        })
    );
    const cancelSpy = vi.spyOn(cloudApi, 'cloudCancelAuth').mockResolvedValue(true);

    render(<BackupView />);

    const connectBtn = await screen.findByRole('button', { name: 'Connect Google Drive' });
    await waitFor(() => expect(connectBtn).toBeEnabled());

    fireEvent.click(connectBtn);
    const cancelBtn = await screen.findByRole('button', { name: 'Cancel' });
    fireEvent.click(cancelBtn);

    await waitFor(() => expect(cancelSpy).toHaveBeenCalled());
    rejectAuth('CANCELLED: Operation cancelled by user.');

    await waitFor(() => expect(connectBtn).toBeEnabled());
    expect(toastSpy).not.toHaveBeenCalledWith(expect.stringContaining('CANCELLED'), 'error', expect.anything());
  });

  it('auto-checks cloud status, renders AddDlcModal rows with center-right badges, and exposes Open save folder & overflow actions', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, 'drive'));
    vi.spyOn(cloudApi, 'cloudListBackupGames').mockResolvedValue(sampleGames);
    const fetchStatusSpy = vi.spyOn(cloudApi, 'cloudFetchRemoteStatus').mockResolvedValue(sampleRemoteStatuses);
    const openFolderSpy = vi.spyOn(cloudApi, 'cloudOpenSaveFolder').mockResolvedValue(undefined);
    const smartSyncSpy = vi.spyOn(cloudApi, 'cloudSmartSyncGame').mockResolvedValue({
      appId: 3618390,
      phase: 'synced',
      direction: 'restore',
      conflict: null,
      syncedAt: 1700000500,
      message: 'Restored game saves and Aether data.',
      savesSynced: true,
      artifactsSynced: true,
      saveSource: 'steamUfs',
    });
    const backupSpy = vi.spyOn(cloudApi, 'cloudBackupGame').mockResolvedValue({
      appId: 3618390,
      phase: 'synced',
      direction: 'backup',
      conflict: null,
      syncedAt: 1700000500,
      message: 'Backed up game saves and Aether data.',
      savesSynced: true,
      artifactsSynced: true,
      saveSource: 'steamUfs',
    });
    const restoreSpy = vi.spyOn(cloudApi, 'cloudRestoreGame').mockResolvedValue({
      appId: 3618390,
      phase: 'synced',
      direction: 'restore',
      conflict: null,
      syncedAt: 1700000600,
      message: 'Restored game saves and Aether data.',
      savesSynced: true,
      artifactsSynced: true,
      saveSource: 'steamUfs',
    });
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      if (cmd === 'get_settings') {
        return makeSettings({
          cloud_provider: 'drive',
          cloud_saves_enabled: true,
          cloud_include_playtime: false,
        });
      }
      if (cmd === 'save_settings') return (args as { settings: AppSettings }).settings;
      return undefined;
    });

    const { container } = render(<BackupView />);

    expect(await screen.findByText('Gamblers Table')).toBeTruthy();
    await waitFor(() => expect(fetchStatusSpy).toHaveBeenCalledOnce());

    // AddDlcModal row styling with center-right badges and NO truncated path preview.
    const gamblersRow = screen.getByText('Gamblers Table').closest('.dlc-row') as HTMLElement;
    expect(gamblersRow).toBeTruthy();
    expect(gamblersRow.querySelector('.backup-game-path-preview')).toBeNull();
    const badgesEl = gamblersRow.querySelector('.dlc-row-badges') as HTMLElement;
    expect(within(badgesEl).getByText('Steam Cloud')).toBeTruthy();
    expect(within(badgesEl).getByText('Cloud newer ↓')).toBeTruthy();
    expect(within(gamblersRow).getByText(/DESKTOP-ROBERTO/)).toBeTruthy();
    expect(within(gamblersRow).getByText(/9\.2 KB/)).toBeTruthy();
    expect(container.querySelector('.action-btn')).toBeNull();

    // Filter buttons hide Unknown Indie under "With saves".
    fireEvent.click(screen.getByRole('button', { name: 'With saves' }));
    expect(screen.queryByText('Unknown Indie')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'All' }));
    expect(screen.getByText('Unknown Indie')).toBeTruthy();

    // Primary smart sync button for cloudNewer is "Restore ↓" and invokes cloudSmartSyncGame.
    fireEvent.click(within(gamblersRow).getByRole('button', { name: 'Restore ↓' }));
    await waitFor(() => {
      expect(smartSyncSpy).toHaveBeenCalledWith({
        appId: 3618390,
        allowSteamKill: false,
        scopeOverride: {
          includeSaves: true,
          includeAchievements: true,
          includePlaytime: false,
          includeLuaManifests: true,
        },
      });
    });

    // Overflow menu exposes Open save folder (enabled for Gamblers Table, disabled for Unknown Indie).
    fireEvent.click(within(gamblersRow).getByRole('button', { name: 'More actions for Gamblers Table' }));
    const openFolderItem = await screen.findByRole('menuitem', { name: 'Open save folder' });
    expect(openFolderItem).toBeEnabled();
    fireEvent.click(openFolderItem);
    await waitFor(() => expect(openFolderSpy).toHaveBeenCalledWith(3618390));

    const indieRow = screen.getByText('Unknown Indie').closest('.dlc-row') as HTMLElement;
    fireEvent.click(within(indieRow).getByRole('button', { name: 'More actions for Unknown Indie' }));
    expect(await screen.findByRole('menuitem', { name: 'Open save folder' })).toBeDisabled();

    // Overflow menu exposes Force Backup and Force Restore.
    fireEvent.click(within(gamblersRow).getByRole('button', { name: 'More actions for Gamblers Table' }));
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Force Backup' }));
    await waitFor(() => {
      expect(backupSpy).toHaveBeenCalledWith(3618390, {
        includeSaves: true,
        includeAchievements: true,
        includePlaytime: false,
        includeLuaManifests: true,
      });
    });

    fireEvent.click(within(gamblersRow).getByRole('button', { name: 'More actions for Gamblers Table' }));
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Force Restore' }));
    await waitFor(() => {
      expect(restoreSpy).toHaveBeenCalledWith({
        appId: 3618390,
        allowSteamKill: false,
        conflictResolution: null,
        scopeOverride: {
          includeSaves: true,
          includeAchievements: true,
          includePlaytime: false,
          includeLuaManifests: true,
        },
      });
    });
  });

  it('offers Restore saves only when Steam is running during restore', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, 'drive'));
    vi.spyOn(cloudApi, 'cloudListBackupGames').mockResolvedValue(sampleGames);
    vi.spyOn(cloudApi, 'cloudFetchRemoteStatus').mockResolvedValue(sampleRemoteStatuses);
    const smartSyncSpy = vi
      .spyOn(cloudApi, 'cloudSmartSyncGame')
      .mockRejectedValueOnce('STEAM_RUNNING:Steam must be closed before restoring achievements or playtime.')
      .mockResolvedValueOnce({
        appId: 3618390,
        phase: 'synced',
        direction: 'restore',
        conflict: null,
        syncedAt: 1700000900,
        message: 'Restored game saves.',
        savesSynced: true,
        artifactsSynced: false,
        saveSource: 'steamUfs',
      });
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === 'get_settings') return makeSettings({ cloud_provider: 'drive', cloud_saves_enabled: true });
      return undefined;
    });

    render(<BackupView />);

    const gamblersRow = (await screen.findByText('Gamblers Table')).closest('.dlc-row') as HTMLElement;
    await waitFor(() => expect(within(gamblersRow).getByRole('button', { name: 'Restore ↓' })).toBeTruthy());

    fireEvent.click(within(gamblersRow).getByRole('button', { name: 'Restore ↓' }));

    const savesOnlyBtn = await screen.findByRole('button', { name: 'Restore saves only' });
    fireEvent.click(savesOnlyBtn);

    await waitFor(() => {
      expect(smartSyncSpy).toHaveBeenNthCalledWith(2, {
        appId: 3618390,
        allowSteamKill: false,
        scopeOverride: {
          includeSaves: true,
          includeAchievements: false,
          includePlaytime: false,
          includeLuaManifests: true,
        },
      });
    });
  });

  it('adds and saves custom save paths via overflow menu modal', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, 'onedrive'));
    vi.spyOn(cloudApi, 'cloudListBackupGames').mockResolvedValue(sampleGames);
    vi.spyOn(cloudApi, 'cloudPickSaveFolder').mockResolvedValue('C:/Users/Alice/AppData/LocalLow/Indie/Saves');
    const setPathsSpy = vi
      .spyOn(cloudApi, 'cloudSetCustomSavePaths')
      .mockResolvedValue(['C:/Users/Alice/AppData/LocalLow/Indie/Saves']);
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === 'get_settings') return makeSettings({ cloud_provider: 'onedrive', cloud_saves_enabled: true });
      return undefined;
    });

    render(<BackupView />);

    const indieRow = (await screen.findByText('Unknown Indie')).closest('.dlc-row') as HTMLElement;
    fireEvent.click(within(indieRow).getByRole('button', { name: 'More actions for Unknown Indie' }));
    fireEvent.click(await screen.findByRole('menuitem', { name: 'Save Paths' }));

    fireEvent.click(await screen.findByRole('button', { name: 'Pick folder' }));
    expect(await screen.findByText('C:/Users/Alice/AppData/LocalLow/Indie/Saves')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Save paths' }));
    await waitFor(() => {
      expect(setPathsSpy).toHaveBeenCalledWith(99999, ['C:/Users/Alice/AppData/LocalLow/Indie/Saves']);
    });
  });

  it('opens conflict modal for a conflicting game and resolves it', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, 'onedrive'));
    vi.spyOn(cloudApi, 'cloudListBackupGames').mockResolvedValue(sampleGames);
    const restoreSpy = vi.spyOn(cloudApi, 'cloudRestoreGame').mockResolvedValue({
      appId: 620,
      phase: 'synced',
      direction: 'restore',
      conflict: null,
      syncedAt: 1700000700,
      message: 'Restored game saves and Aether data.',
    });
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === 'get_settings') return makeSettings({ cloud_provider: 'onedrive', cloud_saves_enabled: true });
      return undefined;
    });

    render(<BackupView />);

    const resolveBtn = await screen.findByRole('button', { name: 'Resolve !' });
    fireEvent.click(resolveBtn);

    const useRemoteBtn = await screen.findByRole('button', { name: 'Use remote' });
    fireEvent.click(useRemoteBtn);

    await waitFor(() => {
      expect(restoreSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          appId: 620,
          conflictResolution: 'useRemote',
        })
      );
    });
  });

  it('restores active sync batch progress on mount and cancels via cloudCancelSync', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue({
      ...makeStatus(true, 'onedrive'),
      activeBatch: {
        active: true,
        completed: 6,
        total: 18,
        currentAppId: 1091500,
        currentStage: 'Checking saves...',
        synced: 5,
        conflicts: 0,
        failed: 0,
        cancelled: false,
      },
    });
    const cancelSyncSpy = vi.spyOn(cloudApi, 'cloudCancelSync').mockResolvedValue(true);
    const toastSpy = vi.spyOn(toast, 'show');
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === 'get_settings') return makeSettings({ cloud_provider: 'onedrive', cloud_saves_enabled: true });
      return undefined;
    });

    render(<BackupView />);

    expect(await screen.findByText(/Syncing 6\/18 — App 1091500 · Checking saves\.\.\./)).toBeTruthy();
    const cancelBtn = screen.getByRole('button', { name: 'Cancel' });
    fireEvent.click(cancelBtn);

    await waitFor(() => expect(cancelSyncSpy).toHaveBeenCalledOnce());
    expect(toastSpy).toHaveBeenCalledWith('Cloud sync cancelled.', 'info', expect.anything());
  });
});
