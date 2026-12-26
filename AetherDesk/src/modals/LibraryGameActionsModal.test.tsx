import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { LibraryGameActionsModal } from './LibraryGameActionsModal';
import type { InstalledGame } from '../hooks/useLibraryGames';
import { invokeMock, mockInvokeCommands } from '../test/tauriMocks';
import { ToastViewport } from '../ui/ToastViewport';

const { useLibraryGamesMock, queryGameStateMock } = vi.hoisted(() => ({
  useLibraryGamesMock: vi.fn(),
  queryGameStateMock: vi.fn(),
}));

vi.mock('../hooks/useLibraryGames', () => ({ useLibraryGames: useLibraryGamesMock }));
vi.mock('../ui/GameHeroImage', () => ({ GameHeroImage: () => null }));

const game = (id: number, state: Partial<InstalledGame> = {}): InstalledGame => ({
  id,
  name: `Game ${id}`,
  appId: String(id),
  installDir: '',
  libraryPath: '',
  gamePath: '',
  installed: false,
  installing: false,
  ...state,
});

const renderModal = (snapshot: InstalledGame, live: InstalledGame[], onStatus = vi.fn()) => {
  useLibraryGamesMock.mockReturnValue({
    games: live,
    isLoading: false,
    isRefreshing: false,
    status: { text: '', type: 'info' },
    setStatus: vi.fn(),
    loadInstalledGames: vi.fn(),
    queryGameState: queryGameStateMock,
    invalidateGameState: vi.fn(),
  });
  render(
    <>
      <LibraryGameActionsModal
        game={snapshot}
        isProcessing={false}
        onClose={vi.fn()}
        onStatus={onStatus}
        onRefresh={vi.fn()}
        onOpenVersionEditor={vi.fn()}
      />
      <ToastViewport />
    </>
  );
  return onStatus;
};

const onlineButton = () => screen.getByRole('button', { name: 'ONLINE' });
const removeButton = () => screen.getByRole('button', { name: 'Remove' });

describe('LibraryGameActionsModal install state', () => {
  beforeEach(() => {
    queryGameStateMock.mockReset();
  });

  it('enables ONLINE and Remove from the live list when Steam finished after the card was opened', () => {
    // The card was clicked while the game was still downloading.
    renderModal(game(100), [game(100, { installed: true, gamePath: 'C:\\Steam\\Game100' })]);

    expect(onlineButton()).toBeEnabled();
    expect(removeButton()).toBeEnabled();
  });

  it('keeps ONLINE, Remove, and Change Version clickable and reports domain guards via toast', async () => {
    queryGameStateMock.mockResolvedValue(true);
    mockInvokeCommands({ is_game_running: false });
    renderModal(game(100, { installing: true }), [game(100, { installing: true })]);
    const user = userEvent.setup();

    expect(onlineButton()).toBeEnabled();
    expect(removeButton()).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Change Version' })).toBeEnabled();

    await user.click(onlineButton());
    expect(await screen.findByText('Online requires the game to be installed in Steam first.')).toBeInTheDocument();

    await user.click(removeButton());
    expect(
      await screen.findByText('Steam is still writing this game; wait for the download to finish.')
    ).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Change Version' }));
    expect(await screen.findByText('Disable updates first to change version.')).toBeInTheDocument();
  });

  it('blocks mutating actions while the game is running but keeps Export enabled', async () => {
    queryGameStateMock.mockResolvedValue(false);
    mockInvokeCommands({
      is_game_running: true,
      export_game_bundle: {
        path: 'C:\\Users\\me\\Downloads\\Game 100.zip',
        pins: 1,
        manifestsIncluded: 1,
        manifestsGenerated: 0,
        manifestsMissing: [],
      },
    });
    const onStatus = renderModal(game(100, { installed: true }), [game(100, { installed: true })]);
    const user = userEvent.setup();

    await user.click(onlineButton());
    expect(await screen.findByText('Game 100 is currently running. Close the game and try again.')).toBeInTheDocument();

    await user.click(removeButton());
    expect(invokeMock).not.toHaveBeenCalledWith('remove_lua_game_from_library', expect.anything());

    await user.click(screen.getByRole('button', { name: 'Export Lua and manifests' }));
    await waitFor(() => expect(onStatus).toHaveBeenCalledWith(expect.stringContaining('Game 100.zip'), 'success'));
  });

  it('offers Remove for a game Steam does not hold at all', async () => {
    renderModal(game(100), [game(100)]);
    const user = userEvent.setup();

    expect(onlineButton()).toBeEnabled();
    expect(removeButton()).toBeEnabled();
    await user.click(onlineButton());
    expect(await screen.findByText('Online requires the game to be installed in Steam first.')).toBeInTheDocument();
  });
});

describe('Remove flow', () => {
  const OWNERSHIP_WARNING = /If you don't legitimately own this game/;

  beforeEach(() => {
    queryGameStateMock.mockResolvedValue(false);
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'remove_lua_game_from_library') {
        return 'App ID 100 removed from Aether library.';
      }
      return undefined;
    });
  });

  it('confirms with the ownership warning before removing an installed game', async () => {
    const onStatus = renderModal(game(100, { installed: true }), [game(100, { installed: true })]);
    const user = userEvent.setup();

    await user.click(removeButton());

    await screen.findByText(OWNERSHIP_WARNING);
    expect(invokeMock).not.toHaveBeenCalledWith('remove_lua_game_from_library', expect.anything());

    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(invokeMock).not.toHaveBeenCalledWith('remove_lua_game_from_library', expect.anything());

    await user.click(removeButton());
    await user.click(screen.getByRole('button', { name: 'Continue' }));

    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('remove_lua_game_from_library', { appId: 100 }));
    await waitFor(() => expect(onStatus).toHaveBeenCalledWith('App ID 100 removed from Aether library.', 'success'));
  });

  it('removes a Lua-only game without a popup', async () => {
    renderModal(game(100), [game(100)]);
    const user = userEvent.setup();

    await user.click(removeButton());

    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('remove_lua_game_from_library', { appId: 100 }));
    expect(screen.queryByText(OWNERSHIP_WARNING)).not.toBeInTheDocument();
  });
});

describe('bundle export', () => {
  const downloadButton = () => screen.getByRole('button', { name: 'Export Lua and manifests' });

  const report = (overrides: Record<string, unknown> = {}) => ({
    path: 'C:\\Users\\me\\Downloads\\Game 100.zip',
    pins: 2,
    manifestsIncluded: 2,
    manifestsGenerated: 1,
    manifestsMissing: [] as string[],
    ...overrides,
  });

  const mockExport = (value: unknown) => {
    invokeMock.mockImplementation(async (command: string) => {
      if (command === 'export_game_bundle') return value;
      return undefined;
    });
  };

  beforeEach(() => {
    queryGameStateMock.mockResolvedValue(false);
  });

  it('saves the Lua and the pinned manifests under the game name', async () => {
    mockExport(report());
    const onStatus = renderModal(game(100), [game(100)]);
    const user = userEvent.setup();

    await user.click(downloadButton());

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('export_game_bundle', { appId: 100, gameName: 'Game 100' })
    );
    await waitFor(() => expect(onStatus).toHaveBeenCalledWith(expect.stringContaining('Game 100.zip'), 'success'));
  });

  it('says which pinned manifests stayed missing instead of claiming a full bundle', async () => {
    mockExport(
      report({
        manifestsIncluded: 1,
        manifestsGenerated: 0,
        manifestsMissing: ['111:1001'],
        generationError: 'no Hubcap API key is configured',
      })
    );
    const onStatus = renderModal(game(100), [game(100)]);
    const user = userEvent.setup();

    await user.click(downloadButton());

    await waitFor(() =>
      expect(onStatus).toHaveBeenCalledWith(expect.stringContaining('1 pinned manifest(s) are missing'), 'info')
    );
  });
});

describe('OFME Clean flow', () => {
  const CLEAN_CONFIRM =
    'Remove online-fix.me crack files? AetherDesk will delete the online-fix.me / SteamFix files and any UCOnline2 files it detects in the game folder. Some legitimate game files may also be removed: you can restore them by verifying the game file integrity.\n\nContinue?';
  const CLEAN_WARNING = 'Crack and UCOnline2 files were removed. Verify integrity of game files.';

  const cleanCalls: Array<{ confirm?: boolean }> = [];

  beforeEach(() => {
    cleanCalls.length = 0;
    queryGameStateMock.mockResolvedValue(false);
    invokeMock.mockImplementation(async (cmd: string, args?: { confirm?: boolean }) => {
      switch (cmd) {
        case 'get_aetheronline':
          return false;
        case 'get_online_status':
          return { state: 'not_configured', record: null };
        case 'get_aether_showonline':
          return false;
        case 'get_aether_excluded':
          return false;
        case 'get_presence_default_mode':
          return false;
        case 'inspect_foreign_online':
          return { ofme: true, uco2: true };
        case 'clean_online_conflicts':
          cleanCalls.push({ confirm: args?.confirm });
          if (args?.confirm) {
            return {
              success: true,
              message: 'Removed 3 online-fix.me / UCOnline2 file(s) from the game folder.',
              record: null,
              confirmationRequired: false,
              warning: CLEAN_WARNING,
            };
          }
          return { success: false, message: CLEAN_CONFIRM, record: null, confirmationRequired: true, warning: null };
        default:
          return undefined;
      }
    });
  });

  const openOnlineChoice = async () => {
    const user = userEvent.setup();
    renderModal(game(100, { installed: true }), [game(100, { installed: true })]);
    await user.click(onlineButton());
    return user;
  };

  it('confirms before deleting and reports the warning afterwards', async () => {
    const user = await openOnlineChoice();

    await screen.findByText(/OFME crack files detected/);
    await user.click(screen.getByRole('button', { name: 'Clean' }));

    await screen.findByText(/Remove online-fix.me crack files/);
    expect(cleanCalls).toEqual([{ confirm: false }]);

    await user.click(screen.getByRole('button', { name: 'Continue' }));

    await screen.findByText(CLEAN_WARNING);
    expect(cleanCalls).toEqual([{ confirm: false }, { confirm: true }]);

    await user.click(screen.getByText('Close'));
    await waitFor(() => expect(screen.queryByText(CLEAN_WARNING)).not.toBeInTheDocument());
  });

  it('cancelling never deletes anything', async () => {
    const user = await openOnlineChoice();

    await screen.findByText(/OFME crack files detected/);
    await user.click(screen.getByRole('button', { name: 'Clean' }));
    await screen.findByText(/Remove online-fix.me crack files/);

    await user.click(screen.getByRole('button', { name: 'Cancel' }));

    await waitFor(() => expect(screen.queryByText(/Remove online-fix.me crack files/)).not.toBeInTheDocument());
    expect(cleanCalls).toEqual([{ confirm: false }]);
  });
});

describe('online presence reads', () => {
  const presenceCalls = () => invokeMock.mock.calls.map(([command]) => command as string);

  const basePresence = {
    get_aetheronline: false,
    get_online_status: { state: 'not_configured', record: null },
    get_aether_showonline: false,
    get_aether_excluded: false,
    get_presence_default_mode: true,
    inspect_foreign_online: { ofme: false, uco2: false },
    set_aether_excluded: 'Aether now ignores this game.',
  };

  const installedGame = () => game(100, { installed: true });

  const openOnlineChoice = async () => {
    const user = userEvent.setup();
    renderModal(installedGame(), [installedGame()]);
    await user.click(onlineButton());
    await screen.findByText(/Aether ignores this game/);
    return user;
  };

  beforeEach(() => {
    queryGameStateMock.mockResolvedValue(false);
  });

  it('opening the online panel never writes presence settings', async () => {
    // The fixture has UCO2 spoofing presence and Show Online on: the panel
    // must read that state and leave the game's presence untouched.
    mockInvokeCommands({
      ...basePresence,
      get_online_status: { state: 'enabled', record: null },
      get_aether_showonline: true,
    });

    await openOnlineChoice();

    expect(presenceCalls()).not.toContain('set_aether_excluded');
    expect(presenceCalls()).toEqual(
      expect.arrayContaining([
        'get_aetheronline',
        'get_online_status',
        'get_aether_showonline',
        'get_aether_excluded',
        'get_presence_default_mode',
        'inspect_foreign_online',
      ])
    );
    // The spoof still shows as None, the mode that keeps invites working.
    expect(screen.getByRole('button', { name: /^None/ })).toHaveClass('online-choice-option--selected');
  });

  it('writes only when the user picks a mode', async () => {
    mockInvokeCommands({ ...basePresence, get_aether_showonline: true });

    const user = await openOnlineChoice();
    await user.click(screen.getByRole('button', { name: /^None/ }));

    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('set_aether_excluded', { appId: 100, enabled: true }));
  });
});

describe('Achievements manager entrypoint', () => {
  beforeEach(() => {
    queryGameStateMock.mockResolvedValue(false);
    mockInvokeCommands({
      get_game_achievements: {
        appId: 100,
        gameName: 'Game 100',
        schemaVersion: 1,
        schemaSource: 'steamCache',
        luaManaged: true,
        saveWarningDismissed: false,
        accountId: 42,
        accounts: [
          {
            accountId: 42,
            steamId64: '76561197960265770',
            personaName: 'Tester',
            isActive: true,
            hasStatsCache: true,
          },
        ],
        unlockedCount: 0,
        totalCount: 1,
        sources: {
          steamBinPresent: true,
          backupBinPresent: false,
          backupJsonPresent: false,
          steamUnlockCount: 0,
          backupUnlockCount: 0,
          mergedFromBackup: false,
          pendingChanges: 0,
          crc: 0,
        },
        achievements: [
          {
            id: 0,
            bucket: 0,
            bit: 0,
            apiName: 'ACH_TEST',
            name: 'Test Unlock',
            description: 'Do a thing',
            hidden: false,
            unlocked: false,
            unlockTime: 0,
            iconUrls: [],
            iconGrayUrls: [],
            progress: null,
          },
        ],
      },
    });
  });

  it('opens the Achievements modal from the icon button and loads game achievements', async () => {
    renderModal(game(100, { installed: true }), [game(100, { installed: true })]);
    const user = userEvent.setup();

    await user.click(screen.getByRole('button', { name: /Achievements/i }));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('get_game_achievements', { appId: 100, accountId: null })
    );
    await screen.findByText('Test Unlock');
  });
});

describe('Repair popup flow', () => {
  const wrenchButton = () => screen.getByRole('button', { name: 'Repair game' });

  beforeEach(() => {
    queryGameStateMock.mockResolvedValue(false);
  });

  it('opens the repair popup and reports local backup restores on Repair Manifests', async () => {
    mockInvokeCommands({
      sync_hubcap_game_manifest: {
        appId: 100,
        pins: 2,
        missing: 0,
        generated: 0,
        installed: 0,
        restored: 2,
        skipped: false,
        acfRepaired: 0,
      },
    });
    const onStatus = renderModal(game(100), [game(100)]);
    const user = userEvent.setup();

    await user.click(wrenchButton());
    await user.click(screen.getByRole('button', { name: /Repair Manifests/i }));

    await waitFor(() =>
      expect(onStatus).toHaveBeenCalledWith(
        'Restored 2 of 2 pinned manifest(s) from local backup into depotcache.',
        'success'
      )
    );
  });

  it('reports already in depotcache when neither restored nor generated', async () => {
    mockInvokeCommands({
      sync_hubcap_game_manifest: {
        appId: 100,
        pins: 2,
        missing: 0,
        generated: 0,
        installed: 0,
        restored: 0,
        skipped: false,
        acfRepaired: 0,
      },
    });
    const onStatus = renderModal(game(100), [game(100)]);
    const user = userEvent.setup();

    await user.click(wrenchButton());
    await user.click(screen.getByRole('button', { name: /Repair Manifests/i }));

    await waitFor(() =>
      expect(onStatus).toHaveBeenCalledWith(
        'All 2 pinned manifest(s) are already in depotcache; nothing to repair.',
        'success'
      )
    );
  });

  it('disables Fix Stuck Update when the game is not installed in Steam', async () => {
    renderModal(game(100), [game(100)]);
    const user = userEvent.setup();

    await user.click(wrenchButton());

    expect(screen.getByRole('button', { name: /Fix Stuck Update/i })).toBeDisabled();
    expect(screen.getByRole('button', { name: /Clear Staging/i })).toBeEnabled();
    expect(screen.getByRole('button', { name: /Repair Manifests/i })).not.toHaveAttribute('title');
    expect(screen.getByRole('button', { name: /Fix Stuck Update/i })).not.toHaveAttribute('title');
    expect(screen.getByRole('button', { name: /Clear Staging/i })).not.toHaveAttribute('title');
  });

  it('prompts Close Steam when Fix Stuck Update hits STEAM_RUNNING and retries with allowSteamKill=true', async () => {
    invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
      if (cmd === 'reset_game_update_state') {
        const payload = args as { appId: number; allowSteamKill: boolean };
        if (!payload.allowSteamKill) {
          throw 'STEAM_RUNNING: Steam is currently running. Close Steam before running this repair.';
        }
        return {
          appId: 100,
          filesUpdated: 1,
          message: 'Reset Steam update state for app 100.',
        };
      }
      if (cmd === 'get_game_presence_state') return { mode: 'none', aetherOnline: false };
      if (cmd === 'get_lua_game_update_state') return { updatesEnabled: true, available: true };
      if (cmd === 'get_installed_lua_manifest_rows') return [];
      return undefined;
    });
    const onStatus = renderModal(game(100, { installed: true }), [game(100, { installed: true })]);
    const user = userEvent.setup();

    await user.click(wrenchButton());
    await user.click(screen.getByRole('button', { name: /Fix Stuck Update/i }));

    await screen.findByText('Close Steam?');
    await user.click(screen.getByRole('button', { name: 'Yes' }));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('reset_game_update_state', { appId: 100, allowSteamKill: true })
    );
    await waitFor(() => expect(onStatus).toHaveBeenCalledWith('Reset Steam update state for app 100.', 'success'));
  });

  it('runs Clear Staging immediately without popup when Steam is already closed', async () => {
    mockInvokeCommands({
      clear_game_download_staging: {
        appId: 100,
        dirsRemoved: 2,
        filesRemoved: 1,
        message: 'Cleared 2 staging folder(s) and 1 patch file(s) for app 100.',
      },
    });
    const onStatus = renderModal(game(100, { installed: true }), [game(100, { installed: true })]);
    const user = userEvent.setup();

    await user.click(wrenchButton());
    await user.click(screen.getByRole('button', { name: /Clear Staging/i }));

    expect(screen.queryByText('Close Steam?')).not.toBeInTheDocument();
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith('clear_game_download_staging', { appId: 100, allowSteamKill: false })
    );
    await waitFor(() =>
      expect(onStatus).toHaveBeenCalledWith('Cleared 2 staging folder(s) and 1 patch file(s) for app 100.', 'success')
    );
  });
});
