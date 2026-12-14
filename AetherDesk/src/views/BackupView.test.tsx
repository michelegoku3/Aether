import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { BackupView } from './BackupView';
import * as cloudApi from '../util/cloudApi';
import type { CloudStatusSnapshot } from '../types/cloud';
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

describe('BackupView', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      if (cmd === 'get_settings') return makeSettings();
      if (cmd === 'save_settings') return (args as { settings: AppSettings }).settings;
      if (cmd === 'install_external_tool') return makeStatus(true).ludusavi;
      return undefined;
    });
  });

  it('shows install buttons when Ludusavi and rclone are missing and explains disabled Test connection', async () => {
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

  it('syncs selectedProvider asynchronously when settings load and shows Google Drive client fields', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, 'onedrive'));
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === 'get_settings') return makeSettings({ cloud_provider: 'onedrive' });
      return undefined;
    });

    render(<BackupView />);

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

    const testBtn = screen.getByRole('button', { name: 'Test connection' });
    expect(testBtn).toBeDisabled();
    expect(testBtn).toHaveAttribute('title', 'Connect a cloud provider first');

    fireEvent.click(connectBtn);
    const cancelBtn = await screen.findByRole('button', { name: 'Cancel' });
    fireEvent.click(cancelBtn);

    await waitFor(() => expect(cancelSpy).toHaveBeenCalled());
    rejectAuth('CANCELLED: Operation cancelled by user.');

    await waitFor(() => expect(connectBtn).toBeEnabled());
    expect(toastSpy).not.toHaveBeenCalledWith(expect.stringContaining('CANCELLED'), 'error', expect.anything());
  });

  it('persists opt-out toggles directly via save_settings and triggers cloudSyncAll', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, 'drive'));
    const syncAllSpy = vi.spyOn(cloudApi, 'cloudSyncAll').mockResolvedValue([
      {
        appId: 620,
        phase: 'synced',
        direction: 'backup',
        conflict: null,
        syncedAt: 1700000000,
        message: 'Cloud backup completed.',
      },
    ]);
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      if (cmd === 'get_settings') return makeSettings({ cloud_provider: 'drive', cloud_saves_enabled: true });
      if (cmd === 'save_settings') return (args as { settings: AppSettings }).settings;
      return undefined;
    });

    const onSettingsUpdated = vi.fn();
    render(<BackupView onSettingsUpdated={onSettingsUpdated} />);

    const syncAllBtn = await screen.findByRole('button', { name: 'Sync all' });
    await waitFor(() => expect(syncAllBtn).toBeEnabled());

    const checkboxes = screen.getAllByRole('checkbox');
    fireEvent.click(checkboxes[1]); // Auto-backup on game exit

    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith(
        'save_settings',
        expect.objectContaining({
          settings: expect.objectContaining({ cloud_auto_sync_on_exit: false }),
        })
      );
    });
    expect(onSettingsUpdated).toHaveBeenCalled();

    fireEvent.click(syncAllBtn);
    await waitFor(() => expect(syncAllSpy).toHaveBeenCalledOnce());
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

  it('shows an info toast instead of error when Sync all is cancelled', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true, 'onedrive'));
    vi.spyOn(cloudApi, 'cloudSyncAll').mockRejectedValue('CANCELLED: Operation cancelled by user.');
    const toastSpy = vi.spyOn(toast, 'show');
    vi.mocked(invoke).mockImplementation(async (cmd) => {
      if (cmd === 'get_settings') return makeSettings({ cloud_provider: 'onedrive', cloud_saves_enabled: true });
      return undefined;
    });

    render(<BackupView />);

    const syncAllBtn = await screen.findByRole('button', { name: 'Sync all' });
    await waitFor(() => expect(syncAllBtn).toBeEnabled());
    fireEvent.click(syncAllBtn);

    await waitFor(() => {
      expect(toastSpy).toHaveBeenCalledWith('Cloud sync cancelled.', 'info', expect.anything());
    });
    expect(toastSpy).not.toHaveBeenCalledWith(expect.stringContaining('CANCELLED'), 'error', expect.anything());
  });
});
