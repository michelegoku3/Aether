import { act, renderHook } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { invokeMock, mockInvokeCommands } from '../test/tauriMocks';
import { useUpdateCoordinator } from './useUpdateCoordinator';

const settings = { hubcap_api_key: '', steam_path: 'C:/Steam' };

describe('useUpdateCoordinator', () => {
  it('loads the installed Desk version with fallback', async () => {
    mockInvokeCommands({ get_desk_version: '1.4.3' });
    const { result } = renderHook(() => useUpdateCoordinator());

    await act(() => result.current.loadDeskVersion());
    expect(result.current.deskVersion).toBe('1.4.3');

    invokeMock.mockRejectedValue(new Error('unavailable'));
    await act(() => result.current.loadDeskVersion());
    expect(result.current.deskVersion).toBe('N/A');
  });

  it('tracks stable/test update metadata', async () => {
    mockInvokeCommands({
      check_aether_desk_update: {
        update_available: true,
        is_test: true,
        installed_version: '1.4.3',
      },
      check_aether_dll_update: { update_available: true, is_test: false },
    });
    const { result } = renderHook(() => useUpdateCoordinator());

    await act(() => Promise.all([result.current.checkDeskUpdates(), result.current.checkDllUpdates(settings)]));

    expect(result.current.deskUpdateAvailable).toBe(true);
    expect(result.current.deskUpdateIsTest).toBe(true);
    expect(result.current.dllUpdateAvailable).toBe(true);
    expect(result.current.dllUpdateIsTest).toBe(false);
  });

  it('skips the DLL update IPC without a configured Steam path', async () => {
    const { result } = renderHook(() => useUpdateCoordinator());

    await act(() => result.current.checkDllUpdates({ ...settings, steam_path: '' }));

    expect(invokeMock).not.toHaveBeenCalled();
    expect(result.current.dllUpdateAvailable).toBe(false);
  });

  it('manual refresh shares one settings read and checks Desk/DLL in parallel', async () => {
    mockInvokeCommands({
      get_settings: settings,
      check_aether_desk_update: { update_available: false, is_test: false },
      check_aether_dll_update: { update_available: false, is_test: false },
    });
    const { result } = renderHook(() => useUpdateCoordinator());

    await act(() => result.current.checkAllUpdates());

    expect(invokeMock).toHaveBeenCalledWith('get_settings');
    expect(invokeMock).toHaveBeenCalledWith('check_aether_desk_update');
    expect(invokeMock).toHaveBeenCalledWith('check_aether_dll_update');
    expect(invokeMock).toHaveBeenCalledWith('check_steam_client_update', { forceRefresh: false });
  });

  it('populates steamUpdateAdvisory on a valid response', async () => {
    const advisory = {
      state: 'update-safe',
      channel: 'stable',
      localBuild: 1700000000,
      latestBuild: 1794536281,
      approvedBuild: 1794536281,
      isBlocked: true,
      minDll: '1.1.1',
      dllUpdateRecommended: false,
      updateAvailable: false,
      downgradeAvailable: false,
      downgradeTargetBuild: null,
    };
    mockInvokeCommands({ check_steam_client_update: advisory });
    const { result } = renderHook(() => useUpdateCoordinator());

    await act(() => result.current.checkSteamClientUpdate(false));

    expect(invokeMock).toHaveBeenCalledWith('check_steam_client_update', { forceRefresh: false });
    expect(result.current.steamUpdateAdvisory).toEqual(advisory);
  });

  it('degrades steamUpdateAdvisory to null on IPC error without breaking Desk/DLL checks', async () => {
    mockInvokeCommands({
      get_settings: settings,
      check_aether_desk_update: { update_available: true, is_test: false, installed_version: '1.6.0' },
      check_aether_dll_update: { update_available: true, is_test: false },
      check_steam_client_update: () => Promise.reject(new Error('network down')),
    });
    const { result } = renderHook(() => useUpdateCoordinator());

    await act(() => result.current.checkAllUpdates());

    expect(result.current.deskUpdateAvailable).toBe(true);
    expect(result.current.dllUpdateAvailable).toBe(true);
    expect(result.current.steamUpdateAdvisory).toBeNull();
  });

  it('ignores out-of-order steamUpdateAdvisory responses via sequence guard', async () => {
    let resolveFirst!: (value: unknown) => void;
    let resolveSecond!: (value: unknown) => void;
    let callCount = 0;

    invokeMock.mockImplementation((cmd: string) => {
      if (cmd !== 'check_steam_client_update') return Promise.resolve(undefined);
      callCount += 1;
      return new Promise((resolve) => {
        if (callCount === 1) resolveFirst = resolve;
        else resolveSecond = resolve;
      });
    });

    const firstAdvisory = {
      state: 'update-safe',
      channel: 'stable',
      localBuild: 1700000000,
      latestBuild: 1794536281,
      approvedBuild: 1794536281,
      isBlocked: true,
      minDll: null,
      dllUpdateRecommended: false,
      updateAvailable: false,
      downgradeAvailable: false,
      downgradeTargetBuild: null,
    };
    const secondAdvisory = {
      state: 'up-to-date',
      channel: 'stable',
      localBuild: 1794536281,
      latestBuild: 1794536281,
      approvedBuild: 1794536281,
      isBlocked: true,
      minDll: null,
      dllUpdateRecommended: false,
      updateAvailable: false,
      downgradeAvailable: false,
      downgradeTargetBuild: null,
    };

    const { result } = renderHook(() => useUpdateCoordinator());

    let p1!: Promise<void>;
    let p2!: Promise<void>;
    act(() => {
      p1 = result.current.checkSteamClientUpdate(false);
      p2 = result.current.checkSteamClientUpdate(true);
    });

    await act(async () => {
      resolveSecond(secondAdvisory);
      await p2;
    });
    expect(result.current.steamUpdateAdvisory).toEqual(secondAdvisory);

    await act(async () => {
      resolveFirst(firstAdvisory);
      await p1;
    });
    expect(result.current.steamUpdateAdvisory).toEqual(secondAdvisory);
  });
});
