import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { AddDlcModal } from './AddDlcModal';
import { mockInvokeCommands } from '../test/tauriMocks';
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
  it('loads DLC catalog, adds entitlement DLC, and installs SmokeAPI from unlocker tab', async () => {
    const applySpy = vi.fn().mockResolvedValue({
      addedDlcs: 1,
      addedDepots: 0,
      stagedManifests: 0,
      missingKeysDlcs: [],
      isDlcOnlyLua: true,
      message: 'Added 1 entitlement DLC(s) to 1245620.lua.',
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
      install_dlc_unlocker: installUnlockerSpy,
    });

    const user = userEvent.setup();
    render(<AddDlcModal appId={1245620} gameName="ELDEN RING" onClose={vi.fn()} />);

    expect(await screen.findByText('Shadow of the Erdtree')).toBeInTheDocument();
    expect(screen.getByText('Owned · DLC-Only')).toBeInTheDocument();
    expect(screen.getByText('Bonus Gesture')).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Add' }));
    await waitFor(() =>
      expect(applySpy).toHaveBeenCalledWith({
        appId: 1245620,
        dlcIds: [2778590],
        mode: 'entitlement',
        source: null,
      })
    );

    await user.click(screen.getByRole('tab', { name: 'DLL Unlocker' }));
    await user.click(screen.getByRole('button', { name: 'Install / Update SmokeAPI' }));
    await waitFor(() =>
      expect(installUnlockerSpy).toHaveBeenCalledWith({
        appId: 1245620,
        kind: 'smokeApi',
        dlcIds: [2778580, 2778590],
        unlockAll: true,
      })
    );
  });
});
