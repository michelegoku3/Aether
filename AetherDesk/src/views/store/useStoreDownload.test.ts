import { act, renderHook, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { StoreGameResult } from '../../hooks/useStoreSearch';
import { invokeMock, mockInvokeCommands } from '../../test/tauriMocks';
import { useStoreDownload } from './useStoreDownload';
import { getToastsSnapshot } from '../../ui/toastStore';

const { loadInstalledGames } = vi.hoisted(() => ({ loadInstalledGames: vi.fn() }));
vi.mock('../../hooks/useLibraryGames', () => ({
  useLibraryGames: () => ({ loadInstalledGames }),
}));
vi.mock('../../hooks/useModalDismiss', () => ({ useModalDismiss: vi.fn() }));

const game: StoreGameResult = {
  id: 10,
  appId: '10',
  name: 'Test Game',
  has_manifest: true,
  has_denuvo: false,
};

const configuredSettings = {
  hubcap_api_key: 'hubcap-key',
  ryuu_api_key: 'ryuu-key',
  show_depotbox_source: true,
  depotbox_api_key: 'depotbox-key',
  steam_path: 'C:/Steam',
};

describe('useStoreDownload', () => {
  beforeEach(() => loadInstalledGames.mockReset());

  it('selects providers in Hubcap, LuaTools, DepotBox, Ryuu priority order', async () => {
    mockInvokeCommands({
      get_settings: configuredSettings,
      get_luatools_auth_status: { signedIn: true },
    });
    const { result } = renderHook(() => useStoreDownload({}));

    await act(() => result.current.openDownload(game));
    expect(result.current.source).toBe('hubcap');

    invokeMock.mockReset();
    mockInvokeCommands({
      get_settings: { ...configuredSettings, hubcap_api_key: '', depotbox_api_key: '' },
      get_luatools_auth_status: { signedIn: true },
    });
    await act(() => result.current.openDownload(game));
    expect(result.current.source).toBe('luatools');

    invokeMock.mockReset();
    mockInvokeCommands({
      get_settings: { ...configuredSettings, hubcap_api_key: '' },
      get_luatools_auth_status: { signedIn: false },
    });
    await act(() => result.current.openDownload(game));
    expect(result.current.source).toBe('depotbox');

    invokeMock.mockReset();
    mockInvokeCommands({
      get_settings: { ...configuredSettings, hubcap_api_key: '', show_depotbox_source: false },
      get_luatools_auth_status: { signedIn: false },
    });
    await act(() => result.current.openDownload(game));
    expect(result.current.showDepotBox).toBe(false);
    expect(result.current.source).toBe('ryuu');
  });

  it('keeps a manually chosen source while provider discovery is in flight', async () => {
    let resolveSettings: (value: unknown) => void = () => {};
    const settingsPromise = new Promise((resolve) => {
      resolveSettings = resolve;
    });
    invokeMock.mockImplementation((command: string) => {
      if (command === 'get_settings') return settingsPromise;
      if (command === 'get_luatools_auth_status') return Promise.resolve({ signedIn: true });
      return Promise.reject(new Error(`Unexpected Tauri command: ${command}`));
    });
    const { result } = renderHook(() => useStoreDownload({}));

    let opening: Promise<void> | undefined;
    act(() => {
      opening = result.current.openDownload(game);
    });
    act(() => result.current.setSource('ryuu'));

    await act(async () => {
      resolveSettings(configuredSettings);
      await opening;
    });

    expect(result.current.source).toBe('ryuu');
  });

  it('falls back to Hubcap when provider discovery fails', async () => {
    invokeMock.mockRejectedValue(new Error('offline'));
    const { result } = renderHook(() => useStoreDownload({}));

    await act(() => result.current.openDownload(game));

    expect(result.current.selectedGame).toEqual(game);
    expect(result.current.source).toBe('hubcap');
  });

  it('blocks Hubcap download when its key is missing', async () => {
    mockInvokeCommands({
      get_settings: {
        ...configuredSettings,
        hubcap_api_key: '',
        ryuu_api_key: '',
        depotbox_api_key: '',
      },
      get_luatools_auth_status: { signedIn: false },
    });
    const { result } = renderHook(() => useStoreDownload({}));
    await act(() => result.current.openDownload(game));

    await act(() => result.current.downloadLatest());

    const toasts = getToastsSnapshot();
    expect(toasts[toasts.length - 1]?.text).toMatch(/Hubcap API Key/i);
    expect(result.current.isDownloading).toBe(false);
    expect(loadInstalledGames).not.toHaveBeenCalled();
  });

  it('downloads latest with the provider-specific command and refreshes consumers', async () => {
    const onRefreshUsage = vi.fn().mockResolvedValue(undefined);
    mockInvokeCommands({
      get_settings: configuredSettings,
      get_luatools_auth_status: { signedIn: false },
      trigger_hubcap_download: 'Installed successfully',
    });
    const { result } = renderHook(() => useStoreDownload({ onRefreshUsage }));
    await act(() => result.current.openDownload(game));

    await act(() => result.current.downloadLatest());

    expect(invokeMock).toHaveBeenCalledWith('trigger_hubcap_download', {
      appId: 10,
      apiKey: 'hubcap-key',
    });
    expect(loadInstalledGames).toHaveBeenCalledOnce();
    expect(onRefreshUsage).toHaveBeenCalledOnce();
    const toasts = getToastsSnapshot();
    expect(toasts[toasts.length - 1]).toMatchObject({ text: 'Installed successfully', type: 'success' });
    expect(result.current.selectedGame).toBeNull();
  });

  it('downloads and prepares versions through the DepotBox commands', async () => {
    mockInvokeCommands({
      get_settings: { ...configuredSettings, hubcap_api_key: '' },
      get_luatools_auth_status: { signedIn: false },
      trigger_depotbox_download: 'DepotBox installed',
      prepare_depotbox_specific_version_download: [],
    });
    const { result } = renderHook(() => useStoreDownload({}));
    await act(() => result.current.openDownload(game));
    expect(result.current.source).toBe('depotbox');

    await act(() => result.current.downloadSpecific());
    expect(invokeMock).toHaveBeenCalledWith('prepare_depotbox_specific_version_download', {
      appId: 10,
      apiKey: 'depotbox-key',
    });

    await act(() => result.current.closeVersion());
    await act(() => result.current.openDownload(game));
    await act(() => result.current.downloadLatest());
    expect(invokeMock).toHaveBeenCalledWith('trigger_depotbox_download', {
      appId: 10,
      apiKey: 'depotbox-key',
    });
  });

  it('uses LuaTools gameName payload and opens the version editor', async () => {
    const rows = [
      {
        rowId: 1,
        appId: 20,
        manifestId: '30',
        enabled: true,
        manifestInput: 'old',
      },
    ];
    mockInvokeCommands({
      get_settings: { ...configuredSettings, hubcap_api_key: '' },
      get_luatools_auth_status: { signedIn: true },
      prepare_luatools_specific_version_download: rows,
    });
    const { result } = renderHook(() => useStoreDownload({}));
    await act(() => result.current.openDownload(game));
    expect(result.current.source).toBe('luatools');

    await act(() => result.current.downloadSpecific());

    expect(invokeMock).toHaveBeenCalledWith('prepare_luatools_specific_version_download', {
      appId: 10,
      gameName: 'Test Game',
    });
    expect(result.current.selectedGame).toBeNull();
    expect(result.current.versionGame).toEqual(game);
    expect(result.current.manifestRows[0].manifestInput).toBe('');
    expect(loadInstalledGames).toHaveBeenCalledOnce();
  });

  it('clears version state when the editor closes', async () => {
    mockInvokeCommands({
      get_settings: configuredSettings,
      get_luatools_auth_status: { signedIn: false },
      prepare_specific_version_download: [],
    });
    const { result } = renderHook(() => useStoreDownload({}));
    await act(() => result.current.openDownload(game));
    await act(() => result.current.downloadSpecific());
    await waitFor(() => expect(result.current.versionGame).toEqual(game));

    act(() => result.current.closeVersion());

    expect(result.current.versionGame).toBeNull();
    expect(result.current.manifestRows).toEqual([]);
  });

  it('does not probe or display LuaTools availability when not signed in', async () => {
    mockInvokeCommands({
      get_settings: configuredSettings,
      get_luatools_auth_status: { signedIn: false },
      check_luatools_availability_bulk: { '10': true },
    });
    const { result } = renderHook(() => useStoreDownload({}));

    await act(() => result.current.openDownload(game));

    expect(result.current.luaToolsAvailable).toBe(false);
    expect(invokeMock).not.toHaveBeenCalledWith('check_luatools_availability_bulk', expect.anything());
  });

  it('probes and displays LuaTools availability when signed in', async () => {
    mockInvokeCommands({
      get_settings: configuredSettings,
      get_luatools_auth_status: { signedIn: true },
      check_luatools_availability_bulk: { '10': true },
    });
    const { result } = renderHook(() => useStoreDownload({}));

    await act(() => result.current.openDownload(game));

    await waitFor(() => expect(result.current.luaToolsAvailable).toBe(true));
    expect(invokeMock).toHaveBeenCalledWith('check_luatools_availability_bulk', { appIds: [10] });
  });
});
