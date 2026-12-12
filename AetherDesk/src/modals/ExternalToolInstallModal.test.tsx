import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ExternalToolInstallModal } from './ExternalToolInstallModal';
import type { ExternalToolStatus } from '../types/externalTools';

const { invokeMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(),
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: listenMock,
}));

const missingSteamless: ExternalToolStatus = {
  toolId: 'steamless',
  displayName: 'Steamless',
  state: 'missing',
  installedVersion: null,
  requiredVersion: 'v3.1.0.5',
  downloadSizeBytes: 624_337,
};

const outdatedUco2: ExternalToolStatus = {
  toolId: 'uco2',
  displayName: 'UCOnline2',
  state: 'outdated',
  installedVersion: 'v1.18.0',
  requiredVersion: 'v1.19.8',
  downloadSizeBytes: 1_042_103,
};

describe('ExternalToolInstallModal', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    listenMock.mockReset();
    listenMock.mockResolvedValue(() => {});
  });

  it('shows a success confirmation and invokes onInstalled when closed', async () => {
    const ready: ExternalToolStatus = {
      ...missingSteamless,
      state: 'ready',
      installedVersion: 'v3.1.0.5',
    };
    invokeMock.mockResolvedValueOnce(ready);
    const onInstalled = vi.fn();
    const onCancel = vi.fn();

    render(<ExternalToolInstallModal status={missingSteamless} onInstalled={onInstalled} onCancel={onCancel} />);

    expect(screen.getByText('Install Steamless')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: 'Install' }));

    await waitFor(() => {
      expect(invokeMock).toHaveBeenCalledWith('install_external_tool', { toolId: 'steamless' });
      expect(screen.getByText('Steamless installed')).toBeTruthy();
      expect(screen.getByText(/installed successfully/i)).toBeTruthy();
    });
    expect(onInstalled).not.toHaveBeenCalled();

    fireEvent.click(screen.getByText('Close'));
    expect(onInstalled).toHaveBeenCalledWith(ready);
    expect(onCancel).not.toHaveBeenCalled();
  });

  it('requires mandatory update for outdated tools with no skip option', () => {
    render(<ExternalToolInstallModal status={outdatedUco2} onInstalled={vi.fn()} onCancel={vi.fn()} />);

    expect(screen.getByText('Update UCOnline2')).toBeTruthy();
    expect(screen.getByText(/v1\.19\.8 is required/i)).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Update' })).toBeTruthy();
    expect(screen.getByRole('button', { name: 'Cancel' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: /continue|skip/i })).toBeNull();
  });

  it('shows the error and switches the primary button to Retry on failure', async () => {
    invokeMock.mockRejectedValueOnce('Checksum verification failed');
    const onInstalled = vi.fn();

    render(<ExternalToolInstallModal status={missingSteamless} onInstalled={onInstalled} onCancel={vi.fn()} />);

    fireEvent.click(screen.getByRole('button', { name: 'Install' }));

    await waitFor(() => {
      expect(screen.getByText('Checksum verification failed')).toBeTruthy();
      expect(screen.getByRole('button', { name: 'Retry' })).toBeTruthy();
    });
    expect(onInstalled).not.toHaveBeenCalled();
  });
});
