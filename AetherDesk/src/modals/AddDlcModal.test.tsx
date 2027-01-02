import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { AddDlcModal } from './AddDlcModal';
import { mockInvokeCommands } from '../test/tauriMocks';
import { ToastViewport } from '../ui/ToastViewport';
import type { GameDlcCatalogResponse } from '../types/dlc';

const catalogFixture: GameDlcCatalogResponse = {
  baseAppId: 1245620,
  baseName: 'ELDEN RING',
  hasLua: false,
  isDlcOnlyLua: true,
  installed: true,
  gamePath: 'C:/Steam/steamapps/common/ELDEN RING',
  dlcs: [
    {
      appId: 2778580,
      name: 'Shadow of the Erdtree',
      imageUrl: '',
      kind: 'depot',
      status: 'missing',
      sizeBytes: 16 * 1024 * 1024 * 1024,
      depots: [],
      inLuaActive: false,
      inLuaDisabled: false,
      disabledInSteamAcf: false,
    },
    {
      appId: 2778590,
      name: 'Bonus Gesture',
      imageUrl: '',
      kind: 'entitlement',
      status: 'missing',
      sizeBytes: null,
      depots: [],
      inLuaActive: false,
      inLuaDisabled: false,
      disabledInSteamAcf: false,
    },
  ],
  unlockerStatus: {
    installedKind: 'none',
    gameDirExists: true,
    steamApi32Count: 0,
    steamApi64Count: 1,
    backupCount: 0,
    canInstall: true,
    cachedSmokeapi: false,
    cachedCreamapi: false,
  },
};

describe('AddDlcModal', () => {
  it('adds base DLCs immediately, opens decryption modal for depot DLCs, and installs SmokeAPI in Tools', async () => {
    const applySpy = vi.fn().mockResolvedValue({
      addedDlcs: 1,
      addedDepots: 0,
      stagedManifests: 0,
      missingKeysDlcs: [],
      isDlcOnlyLua: true,
      message: 'Added 1 entitlement DLC(s) to 1245620.lua.',
    });
    const probeSpy = vi.fn().mockResolvedValue({
      dlcId: 2778580,
      depotCount: 1,
      haveCount: 1,
      canGenerate: true,
    });
    const installUnlockerSpy = vi.fn().mockResolvedValue({
      installedKind: 'smokeApi',
      updatedDlls: 1,
      message: 'Installed SmokeAPI across 1 Steam API DLL(s).',
    });

    mockInvokeCommands({
      get_settings: { show_depotbox_source: false },
      get_game_dlcs: catalogFixture,
      apply_lua_dlcs: applySpy,
      probe_luatools_dlc: probeSpy,
      install_dlc_unlocker: installUnlockerSpy,
    });

    const user = userEvent.setup();
    render(<AddDlcModal appId={1245620} gameName="ELDEN RING" onClose={vi.fn()} />);

    expect(await screen.findByText('Shadow of the Erdtree')).toBeInTheDocument();
    expect(screen.getByText('OWNED GAME, 0/2 ACTIVE DLCs')).toBeInTheDocument();
    expect(screen.getByText('Base')).toBeInTheDocument();
    expect(screen.getByText('Depot')).toBeInTheDocument();

    // Selecting a Base DLC and clicking Add applies it directly without the source picker modal.
    await user.click(screen.getByLabelText('Select Bonus Gesture'));
    await user.click(screen.getByRole('button', { name: 'Add' }));
    await waitFor(() =>
      expect(applySpy).toHaveBeenCalledWith({
        appId: 1245620,
        dlcIds: [2778590],
        mode: 'entitlement',
        source: null,
      })
    );

    // Selecting a Depot DLC and clicking Add opens the decryption source picker modal.
    await user.click(screen.getByLabelText('Select Shadow of the Erdtree'));
    await user.click(screen.getByRole('button', { name: 'Add' }));
    const sourceHeading = await screen.findByText('Decryption Keys Required');
    const sourceDialog = sourceHeading.closest('[role="dialog"]') as HTMLElement;
    expect(sourceDialog).toBeInTheDocument();
    await user.click(within(sourceDialog).getByRole('button', { name: 'Add' }));

    await waitFor(() =>
      expect(applySpy).toHaveBeenCalledWith({
        appId: 1245620,
        dlcIds: [2778580],
        mode: 'luaToolsSingle',
        source: null,
      })
    );

    // Switch to Tools tab and install SmokeAPI.
    await user.click(screen.getByRole('tab', { name: 'Tools' }));
    await user.click(screen.getByRole('button', { name: 'Install' }));
    await waitFor(() =>
      expect(installUnlockerSpy).toHaveBeenCalledWith({
        appId: 1245620,
        kind: 'smokeApi',
        dlcIds: [2778580, 2778590],
        unlockAll: true,
      })
    );
  });

  it('shows an error toast on Install when the selected game is not installed locally', async () => {
    const installUnlockerSpy = vi.fn();
    mockInvokeCommands({
      get_settings: { show_depotbox_source: false },
      get_game_dlcs: {
        ...catalogFixture,
        installed: false,
        gamePath: null,
        unlockerStatus: {
          ...catalogFixture.unlockerStatus,
          gameDirExists: false,
          steamApi64Count: 0,
          canInstall: false,
        },
      },
      install_dlc_unlocker: installUnlockerSpy,
    });

    const user = userEvent.setup();
    render(
      <>
        <AddDlcModal appId={1245620} gameName="ELDEN RING" onClose={vi.fn()} />
        <ToastViewport />
      </>
    );

    await screen.findByText('Shadow of the Erdtree');
    await user.click(screen.getByRole('tab', { name: 'Tools' }));

    const installBtn = screen.getByRole('button', { name: 'Install' });
    expect(installBtn).toBeEnabled();
    await user.click(installBtn);

    expect(await screen.findByText('Tools require the selected game to be installed locally.')).toBeInTheDocument();
    expect(installUnlockerSpy).not.toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'Uninstall' })).toBeDisabled();
  });

  it('renders unreleased DLCs as unselectable No Release rows and excludes them from Select All and summary total', async () => {
    mockInvokeCommands({
      get_settings: { show_depotbox_source: false },
      get_game_dlcs: {
        ...catalogFixture,
        dlcs: [
          ...catalogFixture.dlcs,
          {
            appId: 1340390,
            name: 'project_caligula - test DLC',
            imageUrl: '',
            kind: 'depot',
            status: 'unreleased',
            sizeBytes: 1024,
            depots: [],
            inLuaActive: false,
            inLuaDisabled: false,
            disabledInSteamAcf: false,
          },
        ],
      },
    });

    const user = userEvent.setup();
    render(<AddDlcModal appId={1245620} gameName="ELDEN RING" onClose={vi.fn()} />);

    expect(await screen.findByText('project_caligula - test DLC')).toBeInTheDocument();
    expect(screen.getByText('No Release')).toBeInTheDocument();
    // Summary total counts only releasable DLCs (2, not 3).
    expect(screen.getByText('OWNED GAME, 0/2 ACTIVE DLCs')).toBeInTheDocument();

    const unreleasedCheckbox = screen.getByLabelText('Select project_caligula - test DLC');
    expect(unreleasedCheckbox).toBeDisabled();
    expect(unreleasedCheckbox).not.toBeChecked();

    await user.click(screen.getByText('project_caligula - test DLC'));
    expect(unreleasedCheckbox).not.toBeChecked();

    await user.click(screen.getByRole('button', { name: 'Select All' }));
    expect(screen.getByLabelText('Select Shadow of the Erdtree')).toBeChecked();
    expect(screen.getByLabelText('Select Bonus Gesture')).toBeChecked();
    expect(unreleasedCheckbox).not.toBeChecked();
  });
});
