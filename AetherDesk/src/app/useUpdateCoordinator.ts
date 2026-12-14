import { useCallback, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getSettings, type AppSettings } from '../hooks/useSettings';
import type { SteamUpdateAdvisory } from '../types/steam';
import type { DeskUpdateInfo, DllUpdateInfo } from './types';

/** Owns Desk/DLL update availability, Steam client update advisory, and Desk version label. */
export function useUpdateCoordinator() {
  const [dllUpdateAvailable, setDllUpdateAvailable] = useState(false);
  const [deskVersion, setDeskVersion] = useState('…');
  const [deskUpdateAvailable, setDeskUpdateAvailable] = useState(false);
  const [deskUpdateIsTest, setDeskUpdateIsTest] = useState(false);
  const [dllUpdateIsTest, setDllUpdateIsTest] = useState(false);
  const [steamUpdateAdvisory, setSteamUpdateAdvisory] = useState<SteamUpdateAdvisory | null>(null);
  const steamAdvisorySeqRef = useRef(0);

  const loadDeskVersion = useCallback(async () => {
    try {
      const version = await invoke<string>('get_desk_version');
      setDeskVersion(version || 'N/A');
    } catch {
      setDeskVersion('N/A');
    }
  }, []);

  const checkDeskUpdates = useCallback(async () => {
    try {
      const info = await invoke<DeskUpdateInfo>('check_aether_desk_update');
      console.log('[AetherDesk update check]', info);
      setDeskUpdateAvailable(Boolean(info.update_available));
      setDeskUpdateIsTest(Boolean(info.is_test));
      if (info.installed_version) setDeskVersion(info.installed_version);
    } catch (error) {
      console.error('AetherDesk update check failed:', error);
      setDeskUpdateAvailable(false);
      setDeskUpdateIsTest(false);
    }
  }, []);

  const checkDllUpdates = useCallback(async (settings: AppSettings) => {
    try {
      if (settings.steam_path?.trim()) {
        const info = await invoke<DllUpdateInfo>('check_aether_dll_update');
        console.log('[AetherDLL update check]', info);
        setDllUpdateAvailable(Boolean(info.update_available));
        setDllUpdateIsTest(Boolean(info.is_test));
      } else {
        setDllUpdateAvailable(false);
        setDllUpdateIsTest(false);
      }
    } catch (error) {
      console.error('AetherDLL update check failed:', error);
      setDllUpdateAvailable(false);
      setDllUpdateIsTest(false);
    }
  }, []);

  const checkSteamClientUpdate = useCallback(async (forceRefresh = false) => {
    const seq = ++steamAdvisorySeqRef.current;
    try {
      const advisory = await invoke<SteamUpdateAdvisory>('check_steam_client_update', { forceRefresh });
      if (seq !== steamAdvisorySeqRef.current) return;
      setSteamUpdateAdvisory(advisory ?? null);
    } catch (error) {
      if (seq !== steamAdvisorySeqRef.current) return;
      console.warn('Steam client update advisory check failed:', error);
      setSteamUpdateAdvisory(null);
    }
  }, []);

  const checkAllUpdates = useCallback(async () => {
    const settings = await getSettings();
    await Promise.all([checkDeskUpdates(), checkDllUpdates(settings), checkSteamClientUpdate(false)]);
  }, [checkDeskUpdates, checkDllUpdates, checkSteamClientUpdate]);

  return {
    dllUpdateAvailable,
    deskVersion,
    deskUpdateAvailable,
    deskUpdateIsTest,
    dllUpdateIsTest,
    steamUpdateAdvisory,
    loadDeskVersion,
    checkDeskUpdates,
    checkDllUpdates,
    checkSteamClientUpdate,
    checkAllUpdates,
  };
}
