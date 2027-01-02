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
    expect(invokeMock).toHaveBeenCalledWith('get_all_external_tools_status');
    expect(invokeMock).toHaveBeenCalledWith('check_steam_client_update', { forceRefresh: false });
  });

  it('flags externalToolUpdateAvailable when any external tool is outdated', async () => {
    mockInvokeCommands({
      get_all_external_tools_status: [
        {
          toolId: 'steamless',
          displayName: 'Steamless',
          state: 'outdated',
          installedVersion: 'v0.0.1',
          requiredVersion: 'v3.1.0.5',
          downloadSizeBytes: 610_646,
        },
      ],
    });
    const { result } = renderHook(() => useUpdateCoordinator());

    await act(() => result.current.checkExternalToolUpdates());
    expect(result.current.externalToolUpdateAvailable).toBe(true);

    mockInvokeCommands({
      get_all_external_tools_status: [
        {
          toolId: 'steamless',
          displayName: 'Steamless',
          state: 'ready',
          installedVersion: 'v3.1.0.5',
          requiredVersion: 'v3.1.0.5',
          downloadSizeBytes: 610_646,
        },
      ],
    });
    await act(() => result.current.checkExternalToolUpdates());
    expect(result.current.externalToolUpdateAvailable).toBe(false);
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

  it('ignores out-of-order Desk and DLL update checks and Desk version loads', async () => {
    let resolveDesk1!: (value: unknown) => void;
    let resolveDesk2!: (value: unknown) => void;
    let deskCalls = 0;

    let resolveDll1!: (value: unknown) => void;
    let resolveDll2!: (value: unknown) => void;
    let dllCalls = 0;

    let resolveVer1!: (value: unknown) => void;
    let resolveVer2!: (value: unknown) => void;
    let verCalls = 0;

    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'check_aether_desk_update') {
        deskCalls += 1;
        return new Promise((resolve) => {
          if (deskCalls === 1) resolveDesk1 = resolve;
          else resolveDesk2 = resolve;
        });
      }
      if (cmd === 'check_aether_dll_update') {
        dllCalls += 1;
        return new Promise((resolve) => {
          if (dllCalls === 1) resolveDll1 = resolve;
          else resolveDll2 = resolve;
        });
      }
      if (cmd === 'get_desk_version') {
        verCalls += 1;
        return new Promise((resolve) => {
          if (verCalls === 1) resolveVer1 = resolve;
          else resolveVer2 = resolve;
        });
      }
      return Promise.resolve(undefined);
    });

    const { result } = renderHook(() => useUpdateCoordinator());

    let pDesk1!: Promise<void>;
    let pDesk2!: Promise<void>;
    let pDll1!: Promise<void>;
    let pDll2!: Promise<void>;
    let pVer1!: Promise<void>;
    let pVer2!: Promise<void>;

    act(() => {
      pDesk1 = result.current.checkDeskUpdates();
      pDesk2 = result.current.checkDeskUpdates();
      pDll1 = result.current.checkDllUpdates(settings);
      pDll2 = result.current.checkDllUpdates(settings);
      pVer1 = result.current.loadDeskVersion();
      pVer2 = result.current.loadDeskVersion();
    });

    await act(async () => {
      resolveDesk2({ update_available: false, is_test: false, installed_version: '2.0.0' });
      resolveDll2({ update_available: false, is_test: false });
      resolveVer2('2.0.0');
      await Promise.all([pDesk2, pDll2, pVer2]);
    });

    await act(async () => {
      resolveDesk1({ update_available: true, is_test: true, installed_version: '1.0.0' });
      resolveDll1({ update_available: true, is_test: true });
      resolveVer1('1.0.0');
      await Promise.all([pDesk1, pDll1, pVer1]);
    });

    expect(result.current.deskUpdateAvailable).toBe(false);
    expect(result.current.deskUpdateIsTest).toBe(false);
    expect(result.current.dllUpdateAvailable).toBe(false);
    expect(result.current.dllUpdateIsTest).toBe(false);
    expect(result.current.deskVersion).toBe('2.0.0');
  });
});
