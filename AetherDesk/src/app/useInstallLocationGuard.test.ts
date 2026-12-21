import { act, renderHook, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { invokeMock, mockInvokeCommands } from '../test/tauriMocks';
import { useInstallLocationGuard } from './useInstallLocationGuard';

describe('useInstallLocationGuard', () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it('blocks startup when backend reports a protected install location', async () => {
    mockInvokeCommands({
      get_install_location_status: {
        valid: false,
        installRoot: 'C:\\Users\\Giulia\\Desktop',
        protectedFolder: 'Desktop',
      },
    });
    const { result } = renderHook(() => useInstallLocationGuard());

    await act(async () => {
      await result.current.checkInstallLocation();
    });

    await waitFor(() => expect(result.current.blocked).toBe(true));
    expect(result.current.status).toEqual({
      valid: false,
      installRoot: 'C:\\Users\\Giulia\\Desktop',
      protectedFolder: 'Desktop',
    });
  });

  it('keeps startup unblocked when the install location is valid', async () => {
    mockInvokeCommands({
      get_install_location_status: {
        valid: true,
        installRoot: 'C:\\Users\\Giulia\\Desktop\\AetherDesk',
        protectedFolder: null,
      },
    });
    const { result } = renderHook(() => useInstallLocationGuard());

    await act(async () => {
      await result.current.checkInstallLocation();
    });

    expect(result.current.blocked).toBe(false);
    expect(result.current.status?.valid).toBe(true);
  });

  it('fails open and logs a warning when the IPC call rejects', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    invokeMock.mockRejectedValueOnce(new Error('ipc unavailable'));
    const { result } = renderHook(() => useInstallLocationGuard());

    await act(async () => {
      await result.current.checkInstallLocation();
    });

    expect(result.current.blocked).toBe(false);
    expect(warn).toHaveBeenCalledWith('[startup] Install-location check failed:', expect.any(Error));
    warn.mockRestore();
  });

  it('delegates openFolder and closeApp to backend commands', async () => {
    mockInvokeCommands({
      open_app_folder: undefined,
      force_close_window: undefined,
    });
    const { result } = renderHook(() => useInstallLocationGuard());

    await act(async () => {
      await result.current.openFolder();
      await result.current.closeApp();
    });

    expect(invokeMock).toHaveBeenCalledWith('open_app_folder');
    expect(invokeMock).toHaveBeenCalledWith('force_close_window');
  });
});
