import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { SettingsCloudSection, type SettingsCloudSectionProps } from './SettingsCloudSection';
import * as cloudApi from '../../util/cloudApi';
import type { CloudStatusSnapshot } from '../../types/cloud';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

const makeStatus = (ready: boolean): CloudStatusSnapshot => ({
  setupState: ready ? 'ready' : 'toolsMissing',
  enabled: false,
  autoSyncOnExit: true,
  provider: ready ? 'drive' : '',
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

const baseProps = (): SettingsCloudSectionProps => ({
  cloudSavesEnabled: false,
  setCloudSavesEnabled: vi.fn(),
  cloudProvider: '',
  setCloudProvider: vi.fn(),
  cloudRemoteName: 'aether-cloud',
  cloudRemotePath: 'AetherCloud',
  setCloudRemotePath: vi.fn(),
  cloudAutoSyncOnExit: true,
  setCloudAutoSyncOnExit: vi.fn(),
  cloudIncludeSaves: true,
  setCloudIncludeSaves: vi.fn(),
  cloudIncludeAchievements: true,
  setCloudIncludeAchievements: vi.fn(),
  cloudIncludePlaytime: true,
  setCloudIncludePlaytime: vi.fn(),
  cloudIncludeLuaManifests: true,
  setCloudIncludeLuaManifests: vi.fn(),
  showStatus: vi.fn(),
});

describe('SettingsCloudSection', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it('shows install buttons when Ludusavi and rclone are missing', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(false));
    vi.mocked(invoke).mockResolvedValue(makeStatus(true).ludusavi);

    render(<SettingsCloudSection {...baseProps()} />);

    const installBtn = await screen.findByRole('button', { name: 'Install Ludusavi' });
    fireEvent.click(installBtn);

    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith('install_external_tool', { toolId: 'ludusavi' });
    });
  });

  it('switches provider form inputs when provider changes', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true));

    render(<SettingsCloudSection {...baseProps()} />);

    const select = await screen.findByLabelText('Cloud provider');
    fireEvent.change(select, { target: { value: 's3' } });
    expect(screen.getByLabelText('S3 Endpoint')).toBeTruthy();
    expect(screen.getByLabelText('S3 Bucket')).toBeTruthy();

    fireEvent.change(select, { target: { value: 'webdav' } });
    expect(screen.getByLabelText('WebDAV URL')).toBeTruthy();

    fireEvent.change(select, { target: { value: 'local' } });
    expect(screen.getByLabelText('Local sync folder')).toBeTruthy();
  });

  it('persists opt-out toggles and shows Cancel during OAuth authorization', async () => {
    vi.spyOn(cloudApi, 'cloudGetStatus').mockResolvedValue(makeStatus(true));
    let resolveAuth!: (value: CloudStatusSnapshot) => void;
    vi.spyOn(cloudApi, 'cloudConfigureProvider').mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveAuth = resolve;
        })
    );
    const cancelSpy = vi.spyOn(cloudApi, 'cloudCancelAuth').mockResolvedValue(true);

    const props = baseProps();
    render(<SettingsCloudSection {...props} />);

    // Wait for toolsReady so Connect is enabled
    const connectBtn = await screen.findByRole('button', { name: 'Connect' });
    await waitFor(() => expect((connectBtn as HTMLButtonElement).disabled).toBe(false));

    // Toggle all 4 opt-out switches + auto-sync
    const checkboxes = screen.getAllByRole('checkbox');
    fireEvent.click(checkboxes[1]); // auto-sync
    fireEvent.click(checkboxes[2]); // saves
    fireEvent.click(checkboxes[3]); // achievements
    fireEvent.click(checkboxes[4]); // playtime
    fireEvent.click(checkboxes[5]); // lua/manifests

    expect(props.setCloudAutoSyncOnExit).toHaveBeenCalledWith(false);
    expect(props.setCloudIncludeSaves).toHaveBeenCalledWith(false);
    expect(props.setCloudIncludeAchievements).toHaveBeenCalledWith(false);
    expect(props.setCloudIncludePlaytime).toHaveBeenCalledWith(false);
    expect(props.setCloudIncludeLuaManifests).toHaveBeenCalledWith(false);

    // Start OAuth and click Cancel
    fireEvent.click(connectBtn);
    const cancelBtn = await screen.findByRole('button', { name: 'Cancel' });
    fireEvent.click(cancelBtn);

    await waitFor(() => {
      expect(cancelSpy).toHaveBeenCalled();
    });
    resolveAuth(makeStatus(true));
  });
});
