import { act, renderHook, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { AppSettings } from '../../hooks/useSettings';
import { invokeMock, mockInvokeCommands } from '../../test/tauriMocks';
import type { SettingsGuard } from './types';
import { useSettingsController } from './useSettingsController';
import { DEFAULT_TOAST_DURATIONS, TOAST_EXIT_MS, getToastsSnapshot } from '../../ui/toastStore';

const latestToast = () => {
  const toasts = getToastsSnapshot();
  return toasts[toasts.length - 1] ?? { text: '', type: 'info' };
};

const settings: AppSettings = {
  hubcap_api_key: '',
  steam_path: 'C:/Steam',
  store_currency: 'eur',
  custom_game_name: 'Original',
  enable_test_updates: false,
};

const commandDefaults = (saved: AppSettings = settings) => ({
  get_settings: settings,
  get_appearance_assets: {
    themeExists: false,
    themeName: null,
    wallpaperExists: false,
    wallpaperName: null,
    iconExists: false,
    iconName: null,
    themesDir: '',
    wallpapersDir: '',
    iconsDir: '',
    themeKitDir: '',
  },
  get_presence_default_mode: true,
  get_manifest_restore_enabled: true,
  get_steam_accounts: [{ steamId: '76561199523209859', accountName: 'michelegoku3', personaName: 'michelegoku3' }],
  get_luatools_auth_status: { signedIn: false },
  get_settings_health: { fresh: false, corruptFallback: false },
  reset_settings_to_defaults: settings,
  apply_window_icon: undefined,
  check_steam_path: { valid: true, normalized: 'C:/Steam', error: null },
  save_settings: saved,
});

const createParams = () => ({
  active: true,
  onRefreshUsage: vi.fn().mockResolvedValue(undefined),
  onRefreshCustomCss: vi.fn().mockResolvedValue(undefined),
  onCustomCssChange: vi.fn(),
  onPreviewPersonalWallpaper: vi.fn(),
  onPreviewAlternativeCards: vi.fn(),
  onMissingSteamPath: vi.fn(),
  onTestUpdatesSaved: vi.fn().mockResolvedValue(undefined),
  guardRef: { current: null as SettingsGuard | null },
});

describe('useSettingsController', () => {
  it('hydrates settings and installs the unsaved-settings guard', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result, unmount } = renderHook(() => useSettingsController(params));

    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    expect(result.current.form.customGameName).toBe('Original');
    expect(result.current.presenceDefaultShowOnline).toBe(true);
    expect(params.guardRef.current?.isDirty()).toBe(false);

    act(() => result.current.setField('customGameName', 'Changed'));
    expect(params.guardRef.current?.isDirty()).toBe(true);

    unmount();
    expect(params.guardRef.current).toBeNull();
  });

  it('keeps the presence switch pending until Save', async () => {
    mockInvokeCommands({ ...commandDefaults(), set_presence_default_mode: undefined });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.presenceDefaultShowOnline).toBe(true));

    act(() => result.current.setPresenceDefaultShowOnline(false));

    expect(params.guardRef.current?.isDirty()).toBe(true);
    expect(invokeMock.mock.calls.some(([command]) => command === 'set_presence_default_mode')).toBe(false);

    let success = false;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith('set_presence_default_mode', { showOnline: false });
    expect(params.guardRef.current?.isDirty()).toBe(false);
  });

  it('discards a pending presence change without touching the backend', async () => {
    mockInvokeCommands({ ...commandDefaults(), set_presence_default_mode: undefined });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.presenceDefaultShowOnline).toBe(true));

    act(() => result.current.setPresenceDefaultShowOnline(false));
    act(() => params.guardRef.current?.discard());

    expect(result.current.presenceDefaultShowOnline).toBe(true);
    expect(params.guardRef.current?.isDirty()).toBe(false);
    expect(invokeMock.mock.calls.some(([command]) => command === 'set_presence_default_mode')).toBe(false);
  });

  it('keeps the manifest-restore switch pending until Save', async () => {
    mockInvokeCommands({ ...commandDefaults(), set_manifest_restore_enabled: undefined });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.manifestRestoreOnStartup).toBe(true));

    act(() => result.current.setManifestRestoreOnStartup(false));

    expect(params.guardRef.current?.isDirty()).toBe(true);
    expect(invokeMock.mock.calls.some(([command]) => command === 'set_manifest_restore_enabled')).toBe(false);

    let success = false;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith('set_manifest_restore_enabled', { enabled: false });
    expect(params.guardRef.current?.isDirty()).toBe(false);
  });

  it('applies the icon on Save when the custom-icon switch changed', async () => {
    mockInvokeCommands(commandDefaults({ ...settings, custom_icon_enabled: true }));
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => result.current.setField('customIconEnabled', true));

    expect(params.guardRef.current?.isDirty()).toBe(true);
    expect(invokeMock.mock.calls.some(([command]) => command === 'apply_window_icon')).toBe(false);

    let success = false;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith('apply_window_icon');
    expect(params.guardRef.current?.isDirty()).toBe(false);
  });

  it('saves through the guard and refreshes dependent runtime state', async () => {
    const saved = { ...settings, custom_game_name: 'Changed' };
    mockInvokeCommands(commandDefaults(saved));
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    act(() => result.current.setField('customGameName', 'Changed'));

    let success = false;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith(
      'save_settings',
      expect.objectContaining({
        settings: expect.objectContaining({ custom_game_name: 'Changed' }),
        base: settings,
      })
    );
    expect(params.onRefreshUsage).toHaveBeenLastCalledWith('', undefined, { quiet: false });
    expect(params.onRefreshCustomCss).toHaveBeenCalled();
    expect(latestToast().type).toBe('success');
    expect(params.guardRef.current?.isDirty()).toBe(false);
  });

  it('runs the update check after Save only when the test channel changed', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      save_settings: (args: unknown) => (args as { settings: AppSettings }).settings,
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => result.current.setField('enableTestUpdates', true));
    await act(async () => {
      await result.current.save();
    });
    expect(params.onTestUpdatesSaved).toHaveBeenCalledTimes(1);

    // A later Save that leaves the channel alone must not ask GitHub again.
    act(() => result.current.setField('customGameName', 'Changed'));
    await act(async () => {
      await result.current.save();
    });
    expect(params.onTestUpdatesSaved).toHaveBeenCalledTimes(1);
  });

  it('does not check for updates when the save fails', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      save_settings: () => Promise.reject(new Error('SETTINGS_CONFLICT: changed elsewhere')),
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => result.current.setField('enableTestUpdates', true));
    await act(async () => {
      await result.current.save();
    });

    expect(params.onTestUpdatesSaved).not.toHaveBeenCalled();
  });

  it('rechecks updates when a reset disables the test channel', async () => {
    const enabled = { ...settings, enable_test_updates: true };
    mockInvokeCommands({
      ...commandDefaults(enabled),
      get_settings: enabled,
      reset_settings_to_defaults: { ...settings, enable_test_updates: false },
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    await act(async () => {
      await result.current.reset();
    });

    expect(params.onTestUpdatesSaved).toHaveBeenCalledTimes(1);
  });

  it('does not persist unrelated unsaved form edits on appearance auto-save', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      save_settings: (args: unknown) => (args as { settings: AppSettings }).settings,
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => result.current.setField('enableTestUpdates', true));
    await act(async () => {
      await result.current.persistAppearance({ custom_css_enabled: true });
    });

    expect(invokeMock).toHaveBeenCalledWith(
      'save_settings',
      expect.objectContaining({
        settings: expect.objectContaining({
          custom_css_enabled: true,
          enable_test_updates: false,
        }),
      })
    );
    expect(params.onTestUpdatesSaved).not.toHaveBeenCalled();
  });

  it('leaves the update check alone when a reset keeps the test channel off', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    await act(async () => {
      await result.current.reset();
    });

    expect(params.onTestUpdatesSaved).not.toHaveBeenCalled();
  });

  it('blocks save and signals the host when Steam path validation fails', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      check_steam_path: { valid: false, normalized: '', error: 'missing' },
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    let success = true;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(false);
    expect(params.onMissingSteamPath).toHaveBeenCalledOnce();
    expect(invokeMock.mock.calls.some(([command]) => command === 'save_settings')).toBe(false);
  });

  it('discard restores baseline values and runtime previews', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    act(() => result.current.setField('customGameName', 'Changed'));

    act(() => params.guardRef.current?.discard());

    expect(result.current.form.customGameName).toBe('Original');
    expect(params.onCustomCssChange).toHaveBeenCalledWith(false);
    expect(params.onPreviewPersonalWallpaper).toHaveBeenCalledWith(false, 20);
    expect(params.onPreviewAlternativeCards).toHaveBeenCalledWith(100, 50);
  });

  it('warns instead of rejecting when mount-time refreshes fail', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    params.onRefreshUsage.mockRejectedValueOnce(new Error('usage offline'));

    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    await waitFor(() =>
      expect(warn).toHaveBeenCalledWith('[settings] failed to refresh Hubcap usage:', expect.any(Error))
    );

    warn.mockRestore();
  });

  it('opens devtools on save when the flag turns on', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      save_settings: (args: unknown) => ({
        ...(args as { settings: AppSettings }).settings,
        enable_webview_devtools: true,
      }),
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    act(() => result.current.setField('enableWebviewDevtools', true));

    let success = false;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith('open_webview_devtools');
    expect(invokeMock).not.toHaveBeenCalledWith('close_webview_devtools');
  });

  it('closes devtools on save when the flag turns off', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      save_settings: (args: unknown) => (args as { settings: AppSettings }).settings,
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    // Simulate a previously saved opt-in, then switch it off.
    act(() => result.current.setField('enableWebviewDevtools', true));
    await act(async () => {
      await result.current.save();
    });
    expect(invokeMock).toHaveBeenCalledWith('open_webview_devtools');

    invokeMock.mockClear();
    act(() => result.current.setField('enableWebviewDevtools', false));
    await act(async () => {
      await result.current.save();
    });

    expect(invokeMock).toHaveBeenCalledWith('close_webview_devtools');
    expect(invokeMock).not.toHaveBeenCalledWith('open_webview_devtools');
  });

  it('flags corrupt stored settings for the banner and clears on save', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      get_settings_health: { fresh: false, corruptFallback: true },
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    expect(result.current.settingsCorrupt).toBe(true);

    let success = false;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(true);
    expect(result.current.settingsCorrupt).toBe(false);
  });

  it('reinstalls the guard when dirtiness changes', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    const first = params.guardRef.current;
    expect(first?.isDirty()).toBe(false);
    act(() => result.current.setField('customGameName', 'Changed'));

    expect(params.guardRef.current).not.toBe(first);
    expect(params.guardRef.current?.isDirty()).toBe(true);
  });

  it('saves with a valid api key and keeps it', async () => {
    mockInvokeCommands({ ...commandDefaults(), validate_hubcap_key: true });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    act(() => result.current.setField('apiKey', 'smm_good'));

    let success = false;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith(
      'save_settings',
      expect.objectContaining({
        settings: expect.objectContaining({ hubcap_api_key: 'smm_good' }),
      })
    );
    // A valid key may publish its verdict: the startup warning can be dismissed
    // once and cleared here.
    expect(params.onRefreshUsage).toHaveBeenLastCalledWith('smm_good', undefined, {
      quiet: false,
    });
    expect(latestToast().type).toBe('success');
  });

  it('keeps an inactive api key but saves the rest', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      validate_hubcap_key: false,
      save_settings: (args: unknown) => (args as { settings: AppSettings }).settings,
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    act(() => result.current.setField('apiKey', 'smm_bad'));

    let success = false;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(true);
    expect(result.current.form.apiKey).toBe('smm_bad');
    expect(latestToast().type).toBe('error');
    expect(latestToast().text).toContain('not active');
    expect(invokeMock).toHaveBeenCalledWith(
      'save_settings',
      expect.objectContaining({
        settings: expect.objectContaining({ hubcap_api_key: 'smm_bad' }),
      })
    );
    // The inline message already told the user; the badge follows quietly, so
    // saving a bad key does not open the global expired-key modal.
    expect(params.onRefreshUsage).toHaveBeenLastCalledWith('smm_bad', undefined, {
      quiet: true,
    });
  });

  it('saves anyway when key validation fails on the network', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      validate_hubcap_key: () => Promise.reject(new Error('net down')),
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    act(() => result.current.setField('apiKey', 'smm_maybe'));

    let success = false;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(true);
    expect(latestToast().text).toContain('could not be validated');
  });

  it('blocks enabling updates without a valid key', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    act(() => result.current.setField('downloadGamesWithUpdatesOn', true));

    let success = true;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(false);
    expect(result.current.showHubcapWarning).toBe(true);
    expect(invokeMock.mock.calls.some(([command]) => command === 'save_settings')).toBe(false);
  });

  it('surfaces backend hubcap and conflict failures distinctly', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      save_settings: () => Promise.reject(new Error('HUBCAP_KEY_REQUIRED_FOR_UPDATES: key rotated')),
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    let success = true;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(false);
    expect(result.current.showHubcapWarning).toBe(true);
    expect(result.current.settingsConflict).toBe(false);
  });

  it('flags settings conflicts from failed saves', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      save_settings: () => Promise.reject(new Error('SETTINGS_CONFLICT: changed elsewhere')),
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    let success = true;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(false);
    expect(result.current.settingsConflict).toBe(true);
  });

  it('changeDownloadUpdates covers off, missing, invalid and valid keys', async () => {
    mockInvokeCommands({ ...commandDefaults(), validate_hubcap_key: true });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    await act(async () => {
      await result.current.changeDownloadUpdates(false);
    });
    expect(result.current.form.downloadGamesWithUpdatesOn).toBe(false);

    await act(async () => {
      await result.current.changeDownloadUpdates(true);
    });
    expect(result.current.showHubcapWarning).toBe(true);

    act(() => result.current.setField('apiKey', 'smm_good'));
    await act(async () => {
      await result.current.changeDownloadUpdates(true);
    });
    expect(result.current.form.downloadGamesWithUpdatesOn).toBe(true);
    expect(latestToast().type).toBe('success');
  });

  it('changeDownloadUpdates warns on invalid keys and validation errors', async () => {
    mockInvokeCommands({ ...commandDefaults(), validate_hubcap_key: false });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    act(() => result.current.setField('apiKey', 'smm_bad'));

    await act(async () => {
      await result.current.changeDownloadUpdates(true);
    });

    expect(result.current.form.downloadGamesWithUpdatesOn).toBe(false);
    expect(result.current.showHubcapWarning).toBe(true);
  });

  it('reset restores defaults and reports failures', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    await act(async () => {
      await result.current.reset();
    });

    expect(latestToast().type).toBe('success');
    expect(invokeMock).toHaveBeenCalledWith('reset_settings_to_defaults');
  });

  it('gates reset behind the confirmation popup', async () => {
    mockInvokeCommands(commandDefaults());
    const { result } = renderHook(() => useSettingsController(createParams()));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    expect(result.current.resetConfirmOpen).toBe(false);
    act(() => result.current.requestReset());
    expect(result.current.resetConfirmOpen).toBe(true);

    act(() => result.current.cancelReset());
    expect(result.current.resetConfirmOpen).toBe(false);
    expect(invokeMock).not.toHaveBeenCalledWith('reset_settings_to_defaults');

    act(() => result.current.requestReset());
    await act(async () => {
      await result.current.confirmReset();
    });

    expect(invokeMock).toHaveBeenCalledWith('reset_settings_to_defaults');
    expect(result.current.resetConfirmOpen).toBe(false);
    expect(result.current.resetBusy).toBe(false);
  });

  it('reloadSaved reloads and reports failures', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    await act(async () => {
      await result.current.reloadSaved();
    });

    expect(latestToast().type).toBe('info');
  });

  it('reloadSaved reports backend failures', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      get_settings: () => Promise.reject(new Error('disk gone')),
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith('get_settings'));

    await act(async () => {
      await result.current.reloadSaved();
    });

    expect(latestToast().type).toBe('error');
  });

  it('persistAppearance saves the appearance patch', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    await act(async () => {
      await result.current.persistAppearance({ custom_css_enabled: true });
    });

    expect(invokeMock).toHaveBeenCalledWith(
      'save_settings',
      expect.objectContaining({
        settings: expect.objectContaining({ custom_css_enabled: true }),
      })
    );
  });

  it('hydrates the Steam account list for the owner picker', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));

    await waitFor(() => expect(result.current.steamAccountsLoaded).toBe(true));
    expect(result.current.steamAccounts).toHaveLength(1);
    expect(invokeMock).toHaveBeenCalledWith('get_steam_accounts');
  });

  it('refreshes the account list when the window regains focus', async () => {
    // Steam rewrites loginusers.vdf when an account signs in or out; the picker
    // must not keep offering the list read at mount time.
    const first = { steamId: '76561199523209859', accountName: 'a', personaName: 'A' };
    const second = { steamId: '76561199876393402', accountName: 'b', personaName: 'B' };
    let reads = 0;
    mockInvokeCommands({
      ...commandDefaults(),
      get_steam_accounts: () => {
        reads += 1;
        return reads === 1 ? [first] : [first, second];
      },
    });
    const { result } = renderHook(() => useSettingsController(createParams()));
    await waitFor(() => expect(result.current.steamAccounts).toHaveLength(1));

    act(() => {
      window.dispatchEvent(new Event('focus'));
    });

    await waitFor(() => expect(result.current.steamAccounts).toHaveLength(2));
  });

  it('distinguishes an unreadable account list from an empty one', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      get_steam_accounts: () => Promise.reject(new Error('loginusers.vdf unreadable')),
    });
    const { result } = renderHook(() => useSettingsController(createParams()));

    await waitFor(() => expect(result.current.steamAccountsLoaded).toBe(true));
    expect(result.current.steamAccountsError).toBe(true);
    expect(result.current.steamAccounts).toEqual([]);
  });

  it('blocks saving the banner without an owner account', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => {
      result.current.setField('libraryBannerEnabled', true);
      result.current.setField('libraryBannerAppIds', '4656000');
    });
    await act(async () => {
      await result.current.save();
    });

    expect(latestToast().type).toBe('error');
    expect(invokeMock.mock.calls.some(([command]) => command === 'save_settings')).toBe(false);
  });

  it('blocks saving a SteamID64 above the unsigned 64-bit range', async () => {
    mockInvokeCommands(commandDefaults());
    const { result } = renderHook(() => useSettingsController(createParams()));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => {
      result.current.setField('libraryBannerEnabled', true);
      result.current.setField('libraryBannerSteamId', '18446744073709551616');
      result.current.setField('libraryBannerAppIds', '4656000');
    });
    await act(async () => {
      await result.current.save();
    });

    expect(latestToast().type).toBe('error');
    expect(invokeMock.mock.calls.some(([command]) => command === 'save_settings')).toBe(false);
  });

  it('blocks saving the banner with an invalid App ID', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => {
      result.current.setField('libraryBannerEnabled', true);
      result.current.setField('libraryBannerSteamId', '76561199523209859');
      result.current.setField('libraryBannerAppIds', '4656000 nope');
    });
    await act(async () => {
      await result.current.save();
    });

    expect(latestToast().text).toContain('Invalid App ID');
    expect(invokeMock.mock.calls.some(([command]) => command === 'save_settings')).toBe(false);
  });

  it('persists a valid library banner configuration', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => {
      result.current.setField('libraryBannerEnabled', true);
      result.current.setField('libraryBannerSteamId', '76561199523209859');
      result.current.setField('libraryBannerAppIds', '4656000, 4108000');
    });
    let success = false;
    await act(async () => {
      success = await result.current.save();
    });

    expect(success).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith(
      'save_settings',
      expect.objectContaining({
        settings: expect.objectContaining({
          library_banner_enabled: true,
          library_banner_appids: [4108000, 4656000],
          library_banner_steamid: '76561199523209859',
        }),
      })
    );
  });

  it('boots degraded when auxiliary services fail', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    mockInvokeCommands({
      ...commandDefaults(),
      get_presence_default_mode: () => Promise.reject(new Error('down')),
      get_manifest_restore_enabled: () => Promise.reject(new Error('down')),
      get_settings_health: () => Promise.reject(new Error('down')),
    });
    const params = createParams();
    params.onRefreshUsage.mockRejectedValueOnce(new Error('down'));
    renderHook(() => useSettingsController(params));

    // presence, manifest, health and usage catch-handlers.
    await waitFor(() => expect(warn.mock.calls.length).toBeGreaterThanOrEqual(4));
    warn.mockRestore();
  });

  it('clears transient status after a timeout', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    vi.useFakeTimers();
    try {
      act(() => result.current.showStatus('hello', 'info'));
      expect(latestToast().text).toBe('hello');
      act(() => {
        vi.advanceTimersByTime(DEFAULT_TOAST_DURATIONS.info + TOAST_EXIT_MS);
      });
      expect(getToastsSnapshot()).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it('appearance picks flow through the form adapters', async () => {
    mockInvokeCommands({
      ...commandDefaults(),
      pick_theme_file: 'frieren.css',
      pick_wallpaper_file: 'frieren.jpg',
      pick_icon_file: 'aether_genshin.ico',
      save_settings: (args: unknown) => (args as { settings: AppSettings }).settings,
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    await act(async () => {
      await result.current.appearance.pickTheme();
    });
    expect(result.current.form.themeSelectedFile).toBe('frieren.css');

    await act(async () => {
      await result.current.appearance.pickWallpaper();
    });
    expect(result.current.form.wallpaperSelectedFile).toBe('frieren.jpg');

    await act(async () => {
      await result.current.appearance.pickIcon();
    });
    expect(result.current.form.iconSelectedFile).toBe('aether_genshin.ico');
    expect(result.current.form.customIconEnabled).toBe(true);
  });

  it('a stale status timer never clears a newer message', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    vi.useFakeTimers();
    try {
      act(() => result.current.showStatus('First message', 'info'));
      act(() => {
        vi.advanceTimersByTime(DEFAULT_TOAST_DURATIONS.info - 500);
      });
      // A newer message replaces the first one before its timer fires.
      act(() => result.current.showStatus('Second message', 'info'));
      act(() => {
        vi.advanceTimersByTime(1000);
      });
      // The first timer would have fired here: the live message must survive it.
      expect(latestToast().text).toBe('Second message');
      act(() => {
        vi.advanceTimersByTime(DEFAULT_TOAST_DURATIONS.info + TOAST_EXIT_MS);
      });
      expect(getToastsSnapshot()).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it('hydrates only on the first activation of the Settings tab', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const settingsReads = () => invokeMock.mock.calls.filter(([command]) => command === 'get_settings').length;
    const { result, rerender } = renderHook(({ active }) => useSettingsController({ ...params, active }), {
      initialProps: { active: false },
    });

    await act(async () => {});
    expect(settingsReads()).toBe(0);

    rerender({ active: true });
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    expect(settingsReads()).toBe(1);

    rerender({ active: false });
    rerender({ active: true });
    expect(settingsReads()).toBe(1);
  });

  it('suppresses in-flight persist progress messages and shows completion toasts', async () => {
    mockInvokeCommands(commandDefaults());
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    vi.useFakeTimers();
    try {
      act(() => result.current.showStatus('Validating...', 'info', { persist: true }));
      expect(getToastsSnapshot()).toHaveLength(0);
      // Completion message appears and expires normally.
      act(() => result.current.showStatus('done', 'success'));
      expect(latestToast().text).toBe('done');
      act(() => {
        vi.advanceTimersByTime(DEFAULT_TOAST_DURATIONS.success + TOAST_EXIT_MS);
      });
      expect(getToastsSnapshot()).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it('tracks isSaving while a save is in flight and blocks concurrent saves', async () => {
    let resolveSave!: (value: AppSettings) => void;
    const pendingSave = new Promise<AppSettings>((resolve) => {
      resolveSave = resolve;
    });
    mockInvokeCommands({
      ...commandDefaults(),
      save_settings: () => pendingSave,
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));
    expect(result.current.isSaving).toBe(false);

    let firstSavePromise!: Promise<boolean>;
    act(() => {
      firstSavePromise = result.current.save();
    });
    expect(result.current.isSaving).toBe(true);

    // Concurrent save while already saving is ignored.
    let concurrentResult = true;
    await act(async () => {
      concurrentResult = await result.current.save();
    });
    expect(concurrentResult).toBe(false);

    await act(async () => {
      resolveSave(settings);
      const ok = await firstSavePromise;
      expect(ok).toBe(true);
    });
    expect(result.current.isSaving).toBe(false);
  });

  it('gates Save behind the Steam restart prompt when Steam Store Add button is enabled while Steam is running', async () => {
    mockInvokeCommands({
      ...commandDefaults({ ...settings, steam_store_add_button: true }),
      probe_steam_running: true,
      restart_steam: 'Steam restarted.',
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => result.current.setField('steamStoreAddButton', true));
    await act(async () => {
      expect(await result.current.save()).toBe(false);
    });

    expect(invokeMock).toHaveBeenCalledWith('probe_steam_running');
    expect(invokeMock).not.toHaveBeenCalledWith('save_settings', expect.anything());
    expect(result.current.steamRestartPromptOpen).toBe(true);
    expect(latestToast().text).not.toBe('Settings saved successfully!');

    await act(async () => {
      await result.current.confirmSteamRestart();
    });
    expect(invokeMock).toHaveBeenCalledWith('save_settings', expect.anything());
    expect(invokeMock).toHaveBeenCalledWith('restart_steam');
    expect(result.current.steamRestartPromptOpen).toBe(false);
    expect(latestToast().text).toBe('Steam restarted.');
  });

  it('saves immediately without prompting when Steam is closed', async () => {
    mockInvokeCommands({
      ...commandDefaults({ ...settings, steam_store_add_button: true }),
      probe_steam_running: false,
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => result.current.setField('steamStoreAddButton', true));
    await act(async () => {
      expect(await result.current.save()).toBe(true);
    });

    expect(invokeMock).toHaveBeenCalledWith('probe_steam_running');
    expect(invokeMock).toHaveBeenCalledWith('save_settings', expect.anything());
    expect(result.current.steamRestartPromptOpen).toBe(false);
  });

  it('gates Save behind the Steam restart prompt when the library banner is enabled while Steam is running', async () => {
    mockInvokeCommands({
      ...commandDefaults({
        ...settings,
        library_banner_enabled: true,
        library_banner_appids: [400],
        library_banner_steamid: '76561199523209859',
      }),
      probe_steam_running: true,
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => {
      result.current.setField('libraryBannerEnabled', true);
      result.current.setField('libraryBannerAppIds', '400');
      result.current.setField('libraryBannerSteamId', '76561199523209859');
    });
    await act(async () => {
      expect(await result.current.save()).toBe(false);
    });

    expect(invokeMock).not.toHaveBeenCalledWith('save_settings', expect.anything());
    expect(result.current.steamRestartPromptOpen).toBe(true);
  });

  it('skips probing Steam when no restart-requiring setting changed', async () => {
    mockInvokeCommands({
      ...commandDefaults({ ...settings, custom_game_name: 'Changed' }),
      probe_steam_running: true,
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => result.current.setField('customGameName', 'Changed'));
    await act(async () => {
      expect(await result.current.save()).toBe(true);
    });

    expect(invokeMock).not.toHaveBeenCalledWith('probe_steam_running');
    expect(result.current.steamRestartPromptOpen).toBe(false);
  });

  it('aborts Save when the Steam restart prompt is cancelled and prompts again on the next Save', async () => {
    const enabled = {
      ...settings,
      library_banner_enabled: true,
      library_banner_appids: [400],
      library_banner_steamid: '76561199523209859',
    };
    mockInvokeCommands({
      ...commandDefaults(enabled),
      probe_steam_running: true,
      restart_steam: 'Steam restarted.',
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.steamPath).toBe('C:/Steam'));

    act(() => {
      result.current.setField('libraryBannerEnabled', true);
      result.current.setField('libraryBannerAppIds', '400');
      result.current.setField('libraryBannerSteamId', '76561199523209859');
    });
    await act(async () => {
      expect(await result.current.save()).toBe(false);
    });
    expect(result.current.steamRestartPromptOpen).toBe(true);
    expect(invokeMock).not.toHaveBeenCalledWith('save_settings', expect.anything());

    // Cancel leaves settings unsaved (no saved toast) and re-prompts on the next Save.
    act(() => result.current.cancelSteamRestart());
    expect(result.current.steamRestartPromptOpen).toBe(false);
    expect(params.guardRef.current?.isDirty()).toBe(true);
    expect(latestToast().text).not.toBe('Settings saved successfully!');

    await act(async () => {
      expect(await result.current.save()).toBe(false);
    });
    expect(result.current.steamRestartPromptOpen).toBe(true);

    // Confirming persists the settings and restarts Steam.
    await act(async () => {
      await result.current.confirmSteamRestart();
    });
    expect(invokeMock).toHaveBeenCalledWith('save_settings', expect.anything());
    expect(invokeMock).toHaveBeenCalledWith('restart_steam');
    expect(result.current.steamRestartPromptOpen).toBe(false);
    expect(params.guardRef.current?.isDirty()).toBe(false);
  });

  it('gates Save behind the Steam restart prompt when disabling a restart-requiring setting while Steam is running', async () => {
    const initialEnabled = {
      ...settings,
      library_banner_enabled: true,
      library_banner_appids: [400],
      library_banner_steamid: '76561199523209859',
    };
    mockInvokeCommands({
      ...commandDefaults({ ...settings, library_banner_enabled: false }),
      get_settings: initialEnabled,
      probe_steam_running: true,
    });
    const params = createParams();
    const { result } = renderHook(() => useSettingsController(params));
    await waitFor(() => expect(result.current.form.libraryBannerEnabled).toBe(true));

    act(() => result.current.setField('libraryBannerEnabled', false));
    await act(async () => {
      expect(await result.current.save()).toBe(false);
    });

    expect(invokeMock).not.toHaveBeenCalledWith('save_settings', expect.anything());
    expect(result.current.steamRestartPromptOpen).toBe(true);
  });
});
