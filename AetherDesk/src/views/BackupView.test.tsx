import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { BackupView } from './BackupView';
import * as cloudApi from '../util/cloudApi';
import type { BackupGameEntry, CloudStatusSnapshot } from '../types/cloud';
import type { AppSettings } from '../hooks/useSettings';
import { toast } from '../ui/toastStore';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

const makeStatus = (ready: boolean, provider = ready ? 'drive' : ''): CloudStatusSnapshot => ({
  setupState: ready ? (provider ? 'ready' : 'providerUnconfigured') : 'toolsMissing',
  enabled: Boolean(provider),
  autoSyncOnExit: true,
  provider,
  remoteName: 'aether-cloud',
  remotePath: 'AetherCloud',
  machineId: 'pc-test',
  ludusavi: {
    toolId: 'ludusavi',
    displayName: 'Ludusavi',
    state: ready ? 'ready' : 'missing',
    installedVersion: ready ? 'v0.31.0' : null,
    requiredVersion: 'v0.31.0',
    downloadSizeBytes: 13_802_820,
  },
  rclone: {
    toolId: 'rclone',
    displayName: 'rclone',
    state: ready ? 'ready' : 'missing',
    installedVersion: ready ? 'v1.76.1' : null,
    requiredVersion: 'v1.76.1',
    downloadSizeBytes: 31_728_496,
  },
  apps: [],
});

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
      remoteSha256: 'cccc3333dddd4444',
      remoteUpdatedAt: 1700000200,
      remoteMachineId: 'pc-b',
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

describe('BackupView', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.spyOn(cloudApi, 'cloudListBackupGames').mockResolvedValue([]);
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      if (cmd === 'get_settings') return makeSettings();
      if (cmd === 'save_settings') return (args as { settings: AppSettings }).settings;
      if (cmd === 'install_external_tool') return makeStatus(true).ludusavi;
      return undefined;
    });
  });

  it('expands setup by default when tools are missing and shows install buttons', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(false));

    render(<BackupView />);

    const installBtn = await screen.findByRole('button', { name: 'Install Ludusavi' });
    const testBtn = screen.getByRole('button', { name: 'Test connection' });
    expect(testBtn).toBeDisabled();
    expect(testBtn).toHaveAttribute('title', 'Install Ludusavi and rclone first');

    fireEvent.click(installBtn);

    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith('install_external_tool', { toolId: 'ludusavi' });
    });
  });

  it('collapses setup automatically when ready and lets the user expand it to configure provider', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, 'onedrive'));
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === 'get_settings') return makeSettings({ cloud_provider: 'onedrive', cloud_saves_enabled: true });
      return undefined;
    });

    render(<BackupView />);

    const setupBtn = await screen.findByRole('button', { name: 'Setup' });
    expect(screen.queryByLabelText('Cloud provider')).toBeNull();

    fireEvent.click(setupBtn);

    const select = (await screen.findByLabelText('Cloud provider')) as HTMLSelectElement;
    await waitFor(() => expect(select.value).toBe('oneDrive'));

    fireEvent.change(select, { target: { value: 'drive' } });
    expect(screen.getByLabelText('Google Drive Client ID')).toBeTruthy();
    expect(screen.getByLabelText('Google Drive Client Secret')).toBeTruthy();
    expect(screen.getByRole('link', { name: /how to create a Google Drive Client ID/i })).toHaveAttribute(
      'href',
      'https://rclone.org/drive/#making-your-own-client-id'
    );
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

    const connectBtn = await screen.findByRole('button', { name: 'Connect' });
    await waitFor(() => expect(connectBtn).toBeEnabled());

    fireEvent.click(connectBtn);
    const cancelBtn = await screen.findByRole('button', { name: 'Cancel' });
    fireEvent.click(cancelBtn);

    await waitFor(() => expect(cancelSpy).toHaveBeenCalled());
    rejectAuth('CANCELLED: Operation cancelled by user.');

    await waitFor(() => expect(connectBtn).toBeEnabled());
    expect(toastSpy).not.toHaveBeenCalledWith(expect.stringContaining('CANCELLED'), 'error', expect.anything());
  });

  it('renders managed games with source badges, filters them, and passes scopeOverride on per-game Backup/Restore', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, 'onedrive'));
    vi.spyOn(cloudApi, 'cloudListBackupGames').mockResolvedValue(sampleGames);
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
          cloud_provider: 'onedrive',
          cloud_saves_enabled: true,
          cloud_include_playtime: false,
        });
      }
      if (cmd === 'save_settings') return (args as { settings: AppSettings }).settings;
      return undefined;
    });

    render(<BackupView />);

    expect(await screen.findByText('Gamblers Table')).toBeTruthy();
    expect(screen.getByText('Steam Cloud')).toBeTruthy();
    expect(screen.getByText('PCGamingWiki')).toBeTruthy();
    const indieRow = screen.getByText('Unknown Indie').closest('.backup-game-row') as HTMLElement;
    expect(within(indieRow).getByText('No saves')).toBeTruthy();

    // Filter by Conflicts
    fireEvent.click(screen.getByRole('tab', { name: 'Conflicts (1)' }));
    expect(screen.queryByText('Gamblers Table')).toBeNull();
    expect(screen.getByText('Portal 2')).toBeTruthy();

    // Back to All
    fireEvent.click(screen.getByRole('tab', { name: 'All' }));
    const gamblersRow = screen.getByText('Gamblers Table').closest('.backup-game-row') as HTMLElement;

    fireEvent.click(within(gamblersRow).getByRole('button', { name: 'Backup' }));
    await waitFor(() => {
      expect(backupSpy).toHaveBeenCalledWith(3618390, {
        includeSaves: true,
        includeAchievements: true,
        includePlaytime: false,
        includeLuaManifests: true,
      });
    });

    fireEvent.click(within(gamblersRow).getByRole('button', { name: 'Restore' }));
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

  it('adds and saves custom save paths via folder picker modal', async () => {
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

    const indieRow = (await screen.findByText('Unknown Indie')).closest('.backup-game-row') as HTMLElement;
    fireEvent.click(within(indieRow).getByRole('button', { name: 'Paths' }));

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

    const resolveBtn = await screen.findByRole('button', { name: 'Resolve Conflict' });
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
