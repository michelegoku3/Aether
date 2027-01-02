import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { HomeView } from './HomeView';
import { mockInvokeCommands } from '../test/tauriMocks';
import { INITIAL_SUGGEST_ITEMS, SUGGEST_ITEMS_STEP } from '../ui/SearchSuggest';
import { ToastViewport } from '../ui/ToastViewport';
import type { InstalledGame } from '../hooks/useLibraryGames';

const { useLibraryGamesMock } = vi.hoisted(() => ({ useLibraryGamesMock: vi.fn() }));

vi.mock('../hooks/useLibraryGames', () => ({ useLibraryGames: useLibraryGamesMock }));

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

const applyCrackButton = () => screen.getByRole('button', { name: 'Apply Crack' });
const manageCrackButton = () => screen.getByRole('button', { name: 'Manage Crack' });
const addDlcButton = () => screen.getByRole('button', { name: 'ADD DLCs' });

const createDeferred = <T,>() => {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};

/** Type a name and pick the suggestion, exactly like a user would. */
const selectGame = async (name: string) => {
  const user = userEvent.setup();
  await user.type(screen.getByPlaceholderText('Search games by name or App ID...'), name);
  await user.click(await screen.findByRole('button', { name: new RegExp(name) }));
  return user;
};

describe('HomeView game actions', () => {
  beforeEach(() => {
    mockInvokeCommands({
      get_antivirus_exclusion_done: true,
      list_dlc_target_games: [],
      is_game_running: false,
      get_game_dlcs: {
        baseAppId: 100,
        baseName: 'Alpha',
        hasLua: false,
        isDlcOnlyLua: true,
        installed: true,
        gamePath: 'C:/Steam/steamapps/common/Alpha',
        dlcs: [],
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
      },
    });
    useLibraryGamesMock.mockReturnValue({
      games: [game(100, { name: 'Alpha' })],
      isLoading: false,
    });
  });

  it('leaves Apply Crack tooltip-free and reports the requirement only on click', async () => {
    render(
      <>
        <HomeView />
        <ToastViewport />
      </>
    );

    const user = await selectGame('Alpha');

    expect(applyCrackButton()).toBeEnabled();
    expect(applyCrackButton()).not.toHaveAttribute('title');

    await user.click(applyCrackButton());

    await waitFor(() =>
      expect(screen.getByText('Apply Crack requires the selected game to be installed locally.')).toBeInTheDocument()
    );
  });

  it('keeps Home buttons clickable with no game selected and shows a toast', async () => {
    useLibraryGamesMock.mockReturnValue({
      games: [game(100, { name: 'Alpha', installed: false })],
      isLoading: false,
    });
    render(
      <>
        <HomeView />
        <ToastViewport />
      </>
    );

    const user = userEvent.setup();
    expect(addDlcButton()).toBeEnabled();
    expect(applyCrackButton()).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Find Crack' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Steamless' })).toBeEnabled();

    await user.click(addDlcButton());
    expect(await screen.findByText('Select a Lua game first.')).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

    // Selecting a non-installed game lets ADD DLCs open so .lua edits work before install.
    await selectGame('Alpha');
    await user.click(addDlcButton());

    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(await screen.findByRole('tab', { name: 'AetherDLL' })).toBeInTheDocument();
  });

  it('blocks Crack, ADD DLCs, and Steamless with a toast while the game is running', async () => {
    mockInvokeCommands({
      get_antivirus_exclusion_done: true,
      list_dlc_target_games: [],
      is_game_running: true,
      get_crack_status: { hasAppliedCrack: false },
    });
    useLibraryGamesMock.mockReturnValue({
      games: [game(100, { name: 'Alpha', installed: true, gamePath: 'C:/Steam/steamapps/common/Alpha' })],
      isLoading: false,
    });
    render(
      <>
        <HomeView />
        <ToastViewport />
      </>
    );

    const user = await selectGame('Alpha');
    await user.click(applyCrackButton());
    expect(await screen.findByText('Alpha is currently running. Close the game and try again.')).toBeInTheDocument();
    expect(screen.queryByText(/Apply Crack for:/)).not.toBeInTheDocument();

    await user.click(addDlcButton());
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Steamless' }));
    expect(screen.queryByText(/Install Steamless/i)).not.toBeInTheDocument();

    // Find Crack only opens a browser link or browses LuaTools Fixes, so it remains usable.
    await user.click(screen.getByRole('button', { name: 'Find Crack' }));
    expect(
      await screen.findByText('Choose a crack source to open in your browser, or browse LuaTools Fixes.')
    ).toBeInTheDocument();
  });

  it('shows Manage Crack for an installed game with an applied crack and removes it cleanly', async () => {
    let status = { hasAppliedCrack: true };
    const removeMock = vi.fn(() => {
      status = { hasAppliedCrack: false };
      return {
        message: 'Removed 2 crack file(s) from the game.',
        warning: null,
      };
    });
    mockInvokeCommands({
      get_antivirus_exclusion_done: true,
      list_dlc_target_games: [],
      get_crack_status: () => status,
      remove_applied_crack: removeMock,
    });
    useLibraryGamesMock.mockReturnValue({
      games: [game(100, { name: 'Alpha', installed: true, gamePath: 'C:/Steam/steamapps/common/Alpha' })],
      isLoading: false,
    });

    render(
      <>
        <HomeView />
        <ToastViewport />
      </>
    );

    const user = await selectGame('Alpha');
    expect(await screen.findByRole('button', { name: 'Manage Crack' })).toBeInTheDocument();

    await user.click(manageCrackButton());
    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(screen.getByText('Manage Crack', { selector: '.modal-title' })).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Remove Crack' }));

    await waitFor(() => expect(screen.getByText('Removed 2 crack file(s) from the game.')).toBeInTheDocument());
    expect(removeMock).toHaveBeenCalledWith({ appId: 100 });
    expect(await screen.findByRole('button', { name: 'Apply Crack' })).toBeInTheDocument();
  });

  it('opens CrackModal directly on New Crack', async () => {
    let status = { hasAppliedCrack: true };
    mockInvokeCommands({
      get_antivirus_exclusion_done: true,
      list_dlc_target_games: [],
      get_crack_status: () => status,
      remove_applied_crack: () => {
        status = { hasAppliedCrack: false };
        return {
          message: 'Removed 1 crack file(s) from the game.',
          warning: null,
        };
      },
    });
    useLibraryGamesMock.mockReturnValue({
      games: [game(100, { name: 'Alpha', installed: true, gamePath: 'C:/Steam/steamapps/common/Alpha' })],
      isLoading: false,
    });

    render(
      <>
        <HomeView />
        <ToastViewport />
      </>
    );

    const user = await selectGame('Alpha');
    await user.click(await screen.findByRole('button', { name: 'Manage Crack' }));
    await user.click(await screen.findByRole('button', { name: 'New Crack' }));

    expect(await screen.findByText(/Apply Crack:/)).toBeInTheDocument();
    expect(screen.queryByText('Saved crack found')).not.toBeInTheDocument();

    // Closing CrackModal without applying leaves the game on Apply Crack.
    await user.click(screen.getByRole('button', { name: '×' }));
    expect(await screen.findByRole('button', { name: 'Apply Crack' })).toBeInTheDocument();
  });

  it('shows CleanupModal warning when removing a crack with missing original backups', async () => {
    let status = { hasAppliedCrack: true };
    mockInvokeCommands({
      get_antivirus_exclusion_done: true,
      list_dlc_target_games: [],
      get_crack_status: () => status,
      remove_applied_crack: () => {
        status = { hasAppliedCrack: false };
        return {
          message: 'Removed 1 crack file(s) from the game.',
          warning:
            'The crack was removed, but original backup files could not be found so they were not restored. Verify the game file integrity to restore them. Missing originals: steam_api64.dll.',
        };
      },
    });
    useLibraryGamesMock.mockReturnValue({
      games: [game(100, { name: 'Alpha', installed: true, gamePath: 'C:/Steam/steamapps/common/Alpha' })],
      isLoading: false,
    });

    render(
      <>
        <HomeView />
        <ToastViewport />
      </>
    );

    const user = await selectGame('Alpha');
    await user.click(await screen.findByRole('button', { name: 'Manage Crack' }));
    await user.click(screen.getByRole('button', { name: 'Remove Crack' }));

    expect(await screen.findByText('Crack files removed')).toBeInTheDocument();
    expect(screen.getByText(/Missing originals: steam_api64\.dll\./)).toBeInTheDocument();
    const closeButtons = screen.getAllByRole('button', { name: 'Close' });
    await user.click(closeButtons[closeButtons.length - 1]);
    await waitFor(() => expect(screen.queryByText('Crack files removed')).not.toBeInTheDocument());
  });

  it('ignores a stale get_crack_status response when switching games quickly', async () => {
    const alphaProbe = createDeferred<{ hasAppliedCrack: boolean }>();
    mockInvokeCommands({
      get_antivirus_exclusion_done: true,
      list_dlc_target_games: [],
      get_crack_status: (args: unknown) => {
        const appId = Number((args as { appId?: number } | undefined)?.appId);
        if (appId === 100) return alphaProbe.promise;
        return { hasAppliedCrack: false };
      },
    });
    useLibraryGamesMock.mockReturnValue({
      games: [
        game(100, { name: 'Alpha', installed: true, gamePath: 'C:/Steam/steamapps/common/Alpha' }),
        game(200, { name: 'Beta', installed: true, gamePath: 'C:/Steam/steamapps/common/Beta' }),
      ],
      isLoading: false,
    });

    render(<HomeView />);
    const user = await selectGame('Alpha');

    const input = screen.getByPlaceholderText('Search games by name or App ID...');
    await user.clear(input);
    await user.type(input, 'Beta');
    await user.click(await screen.findByRole('button', { name: /Beta/ }));

    alphaProbe.resolve({ hasAppliedCrack: true });
    await waitFor(() => expect(applyCrackButton()).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: 'Manage Crack' })).not.toBeInTheDocument();
  });

  it('refreshes the Home button to Manage Crack after applying a crack in CrackModal', async () => {
    let status = { hasAppliedCrack: false };
    mockInvokeCommands({
      get_antivirus_exclusion_done: true,
      list_dlc_target_games: [],
      get_crack_status: () => status,
      pick_crack_files: ['C:/Downloads/crack.zip'],
      apply_crack: () => {
        status = { hasAppliedCrack: true };
        return 'Crack applied (1 file, 1 replaced).';
      },
    });
    useLibraryGamesMock.mockReturnValue({
      games: [game(100, { name: 'Alpha', installed: true, gamePath: 'C:/Steam/steamapps/common/Alpha' })],
      isLoading: false,
    });

    render(
      <>
        <HomeView />
        <ToastViewport />
      </>
    );

    const user = await selectGame('Alpha');
    await user.click(applyCrackButton());
    await user.click(await screen.findByRole('button', { name: 'Select crack file(s)' }));
    const modalButtons = await screen.findAllByRole('button', { name: 'Apply Crack' });
    await user.click(modalButtons[modalButtons.length - 1]);

    await waitFor(() => expect(screen.getByText('Crack applied (1 file, 1 replaced).')).toBeInTheDocument());
    await user.click(screen.getByRole('button', { name: '×' }));
    expect(await screen.findByRole('button', { name: 'Manage Crack' })).toBeInTheDocument();
  });

  it('opens LuaToolsFixesModal from Find Crack and refreshes Home to Manage Crack after applying a fix', async () => {
    let status = { hasAppliedCrack: false };
    mockInvokeCommands({
      get_antivirus_exclusion_done: true,
      list_dlc_target_games: [],
      get_crack_status: () => status,
      get_luatools_auth_status: { signedIn: true, displayName: 'Roberto', email: null },
      get_luatools_usage: { signedIn: true, usage: 1, limit: 25, isSupporter: false },
      is_game_running: false,
      fetch_luatools_fixes: {
        appid: '100',
        name: 'Alpha',
        headerImage: null,
        fixes: [
          {
            id: 'lt-fix-1',
            title: 'Alpha Bypass',
            description: 'Bypass files',
            tags: [],
            hasManifest: false,
            hasFix: true,
            manifestFilename: null,
            fixFilename: 'alpha_fix.zip',
            createdAt: null,
          },
        ],
      },
      apply_luatools_fix: () => {
        status = { hasAppliedCrack: true };
        return 'LuaTools fix applied: 2 files applied (1 replaced).';
      },
    });
    useLibraryGamesMock.mockReturnValue({
      games: [game(100, { name: 'Alpha', installed: true, gamePath: 'C:/Steam/steamapps/common/Alpha' })],
      isLoading: false,
    });

    render(
      <>
        <HomeView />
        <ToastViewport />
      </>
    );

    const user = await selectGame('Alpha');
    await user.click(screen.getByRole('button', { name: 'Find Crack' }));

    expect(screen.queryByRole('button', { name: 'XATAB' })).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'LuaTools' }));

    expect(await screen.findByText('Alpha Bypass')).toBeInTheDocument();
    const modalButtons = screen.getAllByRole('button', { name: 'Apply Crack' });
    await user.click(modalButtons[modalButtons.length - 1]);

    await waitFor(() =>
      expect(screen.getByText('LuaTools fix applied: 2 files applied (1 replaced).')).toBeInTheDocument()
    );
    await user.click(screen.getByRole('button', { name: 'Close' }));
    expect(await screen.findByRole('button', { name: 'Manage Crack' })).toBeInTheDocument();
  });

  it('shows an error toast instead of opening a popup when LuaTools has no crack', async () => {
    mockInvokeCommands({
      get_antivirus_exclusion_done: true,
      list_dlc_target_games: [],
      get_crack_status: { hasAppliedCrack: false },
      get_luatools_auth_status: { signedIn: true },
      fetch_luatools_fixes: null,
    });
    useLibraryGamesMock.mockReturnValue({
      games: [game(100, { name: 'Alpha', installed: true, gamePath: 'C:/Steam/steamapps/common/Alpha' })],
      isLoading: false,
    });

    render(
      <>
        <HomeView />
        <ToastViewport />
      </>
    );

    const user = await selectGame('Alpha');
    await user.click(screen.getByRole('button', { name: 'Find Crack' }));
    await user.click(screen.getByRole('button', { name: 'LuaTools' }));

    expect(await screen.findByText('LuaTools does not have a crack for this game.')).toBeInTheDocument();
    expect(screen.queryByText(/LuaTools Crack:/i)).not.toBeInTheDocument();
  });

  it('blocks clicking LuaTools in Find Crack with an error toast when not signed in', async () => {
    const fetchFixesMock = vi.fn();
    mockInvokeCommands({
      get_antivirus_exclusion_done: true,
      list_dlc_target_games: [],
      get_crack_status: { hasAppliedCrack: false },
      get_luatools_auth_status: { signedIn: false },
      fetch_luatools_fixes: fetchFixesMock,
    });
    useLibraryGamesMock.mockReturnValue({
      games: [game(100, { name: 'Alpha', installed: true, gamePath: 'C:/Steam/steamapps/common/Alpha' })],
      isLoading: false,
    });

    render(
      <>
        <HomeView />
        <ToastViewport />
      </>
    );

    const user = await selectGame('Alpha');
    await user.click(screen.getByRole('button', { name: 'Find Crack' }));
    await user.click(screen.getByRole('button', { name: 'LuaTools' }));

    expect(await screen.findByText('You must be signed in to LuaTools first.')).toBeInTheDocument();
    expect(fetchFixesMock).not.toHaveBeenCalled();
    expect(screen.queryByText(/LuaTools Crack:/i)).not.toBeInTheDocument();
  });
});

describe('HomeView suggestion window', () => {
  // A whole library is what an empty query offers on focus.
  const libraryGames = Array.from({ length: 50 }, (_, index) => game(index + 1));

  beforeEach(() => {
    mockInvokeCommands({ get_antivirus_exclusion_done: true, list_dlc_target_games: [] });
    useLibraryGamesMock.mockReturnValue({ games: libraryGames, isLoading: false });
  });

  const suggestionButtons = (container: HTMLElement) =>
    Array.from(container.querySelectorAll<HTMLButtonElement>('.home-search-result'));

  /** jsdom has no layout, so the scroll metrics are stubbed on the list. */
  const scrollToBottom = (container: HTMLElement) => {
    const list = container.querySelector<HTMLElement>('.home-search-results');
    if (!list) throw new Error('results list missing');
    Object.defineProperty(list, 'scrollHeight', { configurable: true, value: 2000 });
    Object.defineProperty(list, 'clientHeight', { configurable: true, value: 200 });
    Object.defineProperty(list, 'scrollTop', { configurable: true, value: 1900, writable: true });
    fireEvent.scroll(list);
  };

  it('renders a first window and appends more while scrolling', async () => {
    const { container } = render(<HomeView />);
    const user = userEvent.setup();

    await user.click(screen.getByPlaceholderText('Search games by name or App ID...'));

    expect(suggestionButtons(container)).toHaveLength(INITIAL_SUGGEST_ITEMS);

    scrollToBottom(container);
    expect(suggestionButtons(container)).toHaveLength(INITIAL_SUGGEST_ITEMS + SUGGEST_ITEMS_STEP);
  });

  it('lets keyboard navigation reach a game beyond the first window', async () => {
    const { container } = render(<HomeView />);
    const user = userEvent.setup();
    const input = screen.getByPlaceholderText('Search games by name or App ID...');

    // A query every game matches keeps the list long.
    await user.type(input, 'Game');
    await user.keyboard('{ArrowDown}'.repeat(libraryGames.length + 5));

    const suggestions = suggestionButtons(container);
    expect(suggestions).toHaveLength(libraryGames.length);
    expect(suggestions[suggestions.length - 1]).toHaveClass('active');

    await user.keyboard('{Enter}');
    expect(input).toHaveValue('Game 50');
  });
});
