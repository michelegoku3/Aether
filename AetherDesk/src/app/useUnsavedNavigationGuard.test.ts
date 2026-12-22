import { act, renderHook, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { ActiveUpdateKind } from '../types/ui';
import type { SettingsGuard } from '../views/SettingsView';
import { getToastsSnapshot } from '../ui/toastStore';
import { invokeMock, mockInvokeCommands, requestWindowClose } from '../test/tauriMocks';
import { useUnsavedNavigationGuard, useWindowCloseGuard } from './useUnsavedNavigationGuard';

const validSteamCommands = {
  get_settings: { hubcap_api_key: '', steam_path: 'C:/Steam' },
  check_steam_path: { valid: true, normalized: 'C:/Steam', error: null },
};

const guard = (overrides: Partial<SettingsGuard> = {}): SettingsGuard => ({
  isDirty: () => true,
  save: vi.fn().mockResolvedValue(true),
  discard: vi.fn(),
  ...overrides,
});

const useHarness = (activeUpdate: ActiveUpdateKind | null = null) => {
  const navigation = useUnsavedNavigationGuard();
  const activeUpdateRef = { current: activeUpdate };
  useWindowCloseGuard(navigation.settingsGuardRef, navigation.beginPendingClose, activeUpdateRef);
  return { ...navigation, activeUpdateRef };
};

describe('useUnsavedNavigationGuard', () => {
  it('navigates immediately when Settings are clean', () => {
    const { result } = renderHook(useUnsavedNavigationGuard);

    act(() => result.current.changeTab('store'));

    expect(result.current.activeTab).toBe('store');
    expect(result.current.showUnsavedModal).toBe(false);
  });

  it('defers leaving dirty Settings until Save succeeds', async () => {
    mockInvokeCommands(validSteamCommands);
    const settingsGuard = guard();
    const { result } = renderHook(useUnsavedNavigationGuard);
    act(() => result.current.changeTab('settings'));
    result.current.settingsGuardRef.current = settingsGuard;

    act(() => result.current.changeTab('store'));
    expect(result.current.activeTab).toBe('settings');
    expect(result.current.showUnsavedModal).toBe(true);

    await act(() => result.current.saveUnsaved());

    expect(settingsGuard.save).toHaveBeenCalledOnce();
    expect(result.current.activeTab).toBe('store');
    expect(result.current.showUnsavedModal).toBe(false);
  });

  it('dismisses the modal and drops the pending action when Save fails', async () => {
    const settingsGuard = guard({ save: vi.fn().mockResolvedValue(false) });
    const { result } = renderHook(useUnsavedNavigationGuard);
    act(() => result.current.changeTab('settings'));
    result.current.settingsGuardRef.current = settingsGuard;
    act(() => result.current.changeTab('store'));

    await act(() => result.current.saveUnsaved());

    // The form shows why the save failed; keeping this modal (and its stale
    // pending action) open would stack it over follow-up dialogs.
    expect(result.current.activeTab).toBe('settings');
    expect(result.current.showUnsavedModal).toBe(false);
    expect(result.current.unsavedBusy).toBe(false);

    // The form is still dirty, so the next navigation re-prompts cleanly.
    act(() => result.current.changeTab('store'));
    expect(result.current.showUnsavedModal).toBe(true);
  });

  it('discards before completing a pending tab switch', async () => {
    mockInvokeCommands(validSteamCommands);
    const settingsGuard = guard();
    const { result } = renderHook(useUnsavedNavigationGuard);
    act(() => result.current.changeTab('settings'));
    result.current.settingsGuardRef.current = settingsGuard;
    act(() => result.current.changeTab('library'));

    act(() => result.current.discardUnsaved());

    expect(settingsGuard.discard).toHaveBeenCalledOnce();
    expect(result.current.activeTab).toBe('library');
    await waitFor(() => expect(result.current.showUnsavedModal).toBe(false));
  });

  it('cancels a pending action without discarding edits', () => {
    const settingsGuard = guard();
    const { result } = renderHook(useUnsavedNavigationGuard);
    act(() => result.current.changeTab('settings'));
    result.current.settingsGuardRef.current = settingsGuard;
    act(() => result.current.changeTab('library'));

    act(() => result.current.cancelUnsaved());

    expect(settingsGuard.discard).not.toHaveBeenCalled();
    expect(result.current.activeTab).toBe('settings');
    expect(result.current.showUnsavedModal).toBe(false);
  });

  it('intercepts native close only when Settings are dirty', async () => {
    mockInvokeCommands({ ...validSteamCommands, force_close_window: undefined });
    const settingsGuard = guard();
    const { result } = renderHook(useHarness);
    result.current.settingsGuardRef.current = settingsGuard;

    let close!: ReturnType<typeof requestWindowClose>;
    act(() => {
      close = requestWindowClose();
    });
    expect(close.preventDefault).toHaveBeenCalledOnce();
    expect(result.current.showUnsavedModal).toBe(true);

    await act(() => result.current.saveUnsaved());
    expect(invokeMock).toHaveBeenCalledWith('force_close_window');
  });

  it('lets native close proceed for clean Settings', () => {
    const { result } = renderHook(useHarness);
    result.current.settingsGuardRef.current = guard({ isDirty: () => false });

    let close!: ReturnType<typeof requestWindowClose>;
    act(() => {
      close = requestWindowClose();
    });

    expect(close.preventDefault).not.toHaveBeenCalled();
    expect(result.current.showUnsavedModal).toBe(false);
  });

  it('a close request replaces a pending tab switch', async () => {
    mockInvokeCommands({ ...validSteamCommands, force_close_window: undefined });
    const settingsGuard = guard();
    const { result } = renderHook(useHarness);
    act(() => result.current.changeTab('settings'));
    result.current.settingsGuardRef.current = settingsGuard;
    act(() => result.current.changeTab('store'));

    act(() => {
      requestWindowClose();
    });
    act(() => result.current.discardUnsaved());

    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('force_close_window'));
    expect(result.current.activeTab).toBe('settings');
  });

  it('shows the Steam-path warning without blocking navigation', async () => {
    mockInvokeCommands({
      get_settings: { hubcap_api_key: '', steam_path: '' },
      check_steam_path: { valid: false, normalized: '', error: 'missing' },
    });
    const { result } = renderHook(useUnsavedNavigationGuard);
    act(() => result.current.changeTab('settings'));
    result.current.settingsGuardRef.current = guard({ isDirty: () => false });

    act(() => result.current.changeTab('home'));

    expect(result.current.activeTab).toBe('home');
    await waitFor(() => expect(result.current.showSteamPathWarning).toBe(true));
  });

  it('blocks native close with a deduplicated warning toast while an update is in progress', () => {
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const { result } = renderHook(() => useHarness('steam-update'));
    // Even with dirty Settings, the update guard must take precedence without opening the modal.
    result.current.settingsGuardRef.current = guard({ isDirty: () => true });

    let firstClose!: ReturnType<typeof requestWindowClose>;
    let secondClose!: ReturnType<typeof requestWindowClose>;
    act(() => {
      firstClose = requestWindowClose();
      secondClose = requestWindowClose();
    });

    expect(firstClose.preventDefault).toHaveBeenCalledOnce();
    expect(secondClose.preventDefault).toHaveBeenCalledOnce();
    expect(result.current.showUnsavedModal).toBe(false);
    expect(warnSpy).toHaveBeenCalled();

    const closeToasts = getToastsSnapshot().filter((t) => /finish before closing/i.test(t.text));
    expect(closeToasts).toHaveLength(1);
    expect(closeToasts[0]?.type).toBe('warning');
    expect(closeToasts[0]?.text).toMatch(/steam update/i);

    warnSpy.mockRestore();
  });

  it('allows native close again once the active update clears', () => {
    const { result } = renderHook(() => useHarness('dll-update'));
    result.current.settingsGuardRef.current = guard({ isDirty: () => false });

    act(() => {
      result.current.activeUpdateRef.current = null;
    });

    let close!: ReturnType<typeof requestWindowClose>;
    act(() => {
      close = requestWindowClose();
    });

    expect(close.preventDefault).not.toHaveBeenCalled();
    expect(result.current.showUnsavedModal).toBe(false);
  });
});
