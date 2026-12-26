import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import ChangeVersionModal from './ChangeVersionModal';
import type { LuaManifestRow } from './SpecificVersionModal';
import { ToastViewport } from '../ui/ToastViewport';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

const { useLibraryGamesMock, queryGameStateMock, invalidateGameStateMock } = vi.hoisted(() => ({
  useLibraryGamesMock: vi.fn(),
  queryGameStateMock: vi.fn(),
  invalidateGameStateMock: vi.fn(),
}));

vi.mock('../hooks/useLibraryGames', () => ({ useLibraryGames: useLibraryGamesMock }));

const APP_ID = 480;

interface RenderOptions {
  onClose?: () => void;
  initialRows?: LuaManifestRow[];
}

const renderModal = ({ onClose = vi.fn(), initialRows = [] }: RenderOptions = {}) => {
  useLibraryGamesMock.mockReturnValue({
    loadInstalledGames: vi.fn(),
    queryGameState: queryGameStateMock,
    invalidateGameState: invalidateGameStateMock,
  });
  queryGameStateMock.mockImplementation(async (_appId: number, command: string) => {
    if (command === 'get_installed_lua_manifest_rows') return initialRows;
    return null;
  });
  render(
    <>
      <ChangeVersionModal
        game={{ name: 'Half-Life', appId: String(APP_ID) }}
        initialRows={initialRows}
        onClose={onClose}
      />
      <ToastViewport />
    </>
  );
};

describe('ChangeVersionModal dismissal', () => {
  const row = { rowId: 1, appId: APP_ID, manifestId: '111111', enabled: true };

  it('stays open when the overlay is clicked', async () => {
    const onClose = vi.fn();
    renderModal({ onClose, initialRows: [row] });

    await screen.findByText('Open SteamDB');
    fireEvent.click(document.querySelector('.modal-overlay')!);

    expect(onClose).not.toHaveBeenCalled();
  });

  it('ignores Escape while the manual edits are unsaved', async () => {
    const onClose = vi.fn();
    renderModal({ onClose, initialRows: [row] });

    await waitFor(() => expect(document.querySelector('.version-manifest-input')).not.toBeNull());
    fireEvent.change(document.querySelector('.version-manifest-input')!, { target: { value: '222222' } });
    fireEvent.keyDown(window, { key: 'Escape' });

    expect(onClose).not.toHaveBeenCalled();
  });

  it('closes on Escape when nothing has changed', async () => {
    const onClose = vi.fn();
    renderModal({ onClose, initialRows: [row] });

    await waitFor(() => expect(document.querySelector('.version-manifest-input')).not.toBeNull());
    fireEvent.keyDown(window, { key: 'Escape' });

    expect(onClose).toHaveBeenCalledOnce();
  });
});

describe('ChangeVersionModal non-host depot guard', () => {
  const hostRow: LuaManifestRow = { rowId: 1, appId: 294104, manifestId: '111111', enabled: true };
  const nonHostRow: LuaManifestRow = {
    rowId: 2,
    appId: 294101,
    manifestId: '222222',
    enabled: true,
    hostSkip: {
      reason: 'wrongArch',
      label: '32-bit',
      detail: 'Depot 294101 targets 32-bit Windows, while a 64-bit depot is present for this game.',
    },
  };

  it('marks non-host rows with the orange class and badge', async () => {
    renderModal({ initialRows: [hostRow, nonHostRow] });

    expect(await screen.findByText('32-bit')).toBeInTheDocument();
    const tableRows = document.querySelectorAll('.version-table tbody tr');
    expect(tableRows[0]).not.toHaveClass('version-row-nonhost');
    expect(tableRows[1]).toHaveClass('version-row-nonhost');
    expect(document.querySelectorAll('.version-manifest-input')[1]).toHaveAttribute('readonly');
  });

  it('opens the uniform confirm modal on click/type and keeps ChangeVersionModal open on Escape or Cancel', async () => {
    const onClose = vi.fn();
    renderModal({ onClose, initialRows: [hostRow, nonHostRow] });
    const user = userEvent.setup();

    await screen.findByText('32-bit');
    const nonHostInput = document.querySelectorAll('.version-manifest-input')[1] as HTMLInputElement;
    await user.click(nonHostInput);

    expect(await screen.findByText('Non-applicable depot (32-bit)')).toBeInTheDocument();
    expect(screen.getByText('Depot 294101 is not used on this PC.')).toBeInTheDocument();

    // Escape closes only the stacked confirm modal, not ChangeVersionModal.
    fireEvent.keyDown(window, { key: 'Escape' });
    await waitFor(() => expect(screen.queryByText('Non-applicable depot (32-bit)')).not.toBeInTheDocument());
    expect(onClose).not.toHaveBeenCalled();

    // Typing also triggers the modal without mutating the input; Cancel keeps it locked.
    fireEvent.keyDown(nonHostInput, { key: '9' });
    expect(await screen.findByText('Non-applicable depot (32-bit)')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(nonHostInput.value).toBe('');
    expect(nonHostInput).toHaveAttribute('readonly');
  });

  it('opens the confirm modal on toggle click and unlocks editing after Edit anyway', async () => {
    renderModal({ initialRows: [hostRow, nonHostRow] });
    const user = userEvent.setup();

    await screen.findByText('32-bit');
    const switches = document.querySelectorAll('.version-switch');
    const nonHostSwitch = switches[1] as HTMLLabelElement;
    const nonHostToggle = nonHostSwitch.querySelector('input[type="checkbox"]') as HTMLInputElement;
    expect(nonHostToggle).toBeDisabled();
    await user.click(nonHostSwitch);

    expect(await screen.findByText('Non-applicable depot (32-bit)')).toBeInTheDocument();
    expect(nonHostToggle.checked).toBe(true);

    await user.click(screen.getByRole('button', { name: 'Edit anyway' }));
    await waitFor(() => expect(screen.queryByText('Non-applicable depot (32-bit)')).not.toBeInTheDocument());

    const nonHostInput = document.querySelectorAll('.version-manifest-input')[1] as HTMLInputElement;
    expect(nonHostInput).not.toHaveAttribute('readonly');
    expect(nonHostToggle).not.toBeDisabled();
    await user.type(nonHostInput, '333333');
    expect(nonHostInput.value).toBe('333333');
    await user.click(nonHostSwitch);
    expect(nonHostToggle.checked).toBe(false);
  });
});

describe('ChangeVersionModal status banner and error toast', () => {
  const row: LuaManifestRow = { rowId: 1, appId: APP_ID, manifestId: '111111', enabled: true };

  it('does not show the default Lua ready info banner when rows are valid', async () => {
    renderModal({ initialRows: [row] });

    await screen.findByText('Open SteamDB');
    expect(screen.queryByText(/Lua ready\. Edit manifest IDs/i)).not.toBeInTheDocument();
    expect(document.querySelector('.version-modal-container > .modal-body .version-table-wrapper')).not.toBeNull();
    expect(document.querySelector('.version-modal-container > .modal-body .version-actions')).not.toBeNull();
  });

  it('formats apply errors with the specific version comma phrasing', async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === 'apply_specific_version_edits') {
        throw 'The selected version could not be resolved locally: check the build/version, or configure a Hubcap API key to generate the missing manifests.';
      }
      return null;
    });
    renderModal({ initialRows: [row] });
    const user = userEvent.setup();

    const input = (await waitFor(() => document.querySelector('.version-manifest-input'))) as HTMLInputElement;
    await user.type(input, '222222');
    await user.click(screen.getByRole('button', { name: 'Apply Edits' }));

    expect(
      await screen.findByText(
        'Failed to apply specific version: the selected version could not be resolved locally: check the build/version, or configure a Hubcap API key to generate the missing manifests.'
      )
    ).toBeInTheDocument();
  });

  it('disables and ignores the close X button while Apply Edits is in flight', async () => {
    let resolveApply: ((value: unknown) => void) | null = null;
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === 'apply_specific_version_edits') {
        return new Promise((resolve) => {
          resolveApply = resolve;
        });
      }
      return Promise.resolve(null);
    });
    const onClose = vi.fn();
    renderModal({ onClose, initialRows: [row] });
    const user = userEvent.setup();

    const input = (await waitFor(() => document.querySelector('.version-manifest-input'))) as HTMLInputElement;
    await user.type(input, '222222');
    await user.click(screen.getByRole('button', { name: 'Apply Edits' }));

    const closeBtn = document.querySelector('.modal-close-btn') as HTMLButtonElement;
    expect(closeBtn).toBeDisabled();
    fireEvent.click(closeBtn);
    expect(onClose).not.toHaveBeenCalled();

    resolveApply?.({ updated: true });
    await waitFor(() => expect(closeBtn).not.toBeDisabled());
  });
});
