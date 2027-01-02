import { useCallback, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useLatestRequest } from '../hooks/asyncState';
import { getSettings, type AppSettings } from '../hooks/useSettings';
import type { ExternalToolStatus } from '../types/externalTools';
import type { SteamUpdateAdvisory } from '../types/steam';
import { toErrorMessage } from '../util/errors';
import { logSm } from '../util/smLogger';
import type { DeskUpdateInfo, DllUpdateInfo } from './types';

/** Owns Desk/DLL update availability, Steam client update advisory, and Desk version label. */
export function useUpdateCoordinator() {
  const [dllUpdateAvailable, setDllUpdateAvailable] = useState(false);
  const [deskVersion, setDeskVersion] = useState('…');
  const [deskUpdateAvailable, setDeskUpdateAvailable] = useState(false);
  const [deskUpdateIsTest, setDeskUpdateIsTest] = useState(false);
  const [dllUpdateIsTest, setDllUpdateIsTest] = useState(false);
  const [externalToolUpdateAvailable, setExternalToolUpdateAvailable] = useState(false);
  const [steamUpdateAdvisory, setSteamUpdateAdvisory] = useState<SteamUpdateAdvisory | null>(null);

  const deskVersionReq = useLatestRequest();
  const deskUpdateReq = useLatestRequest();
  const dllUpdateReq = useLatestRequest();
  const externalToolsReq = useLatestRequest();
  const steamAdvisoryReq = useLatestRequest();

  const loadDeskVersion = useCallback(async () => {
    const token = deskVersionReq.begin();
    try {
      const version = await invoke<string>('get_desk_version');
      if (!deskVersionReq.isCurrent(token)) {
        logSm('debug', 'update_coordinator', `lane=desk_version event=stale_discarded token=${token}`, 'ui-runtime');
        return;
      }
      setDeskVersion(version || 'N/A');
      logSm(
        'debug',
        'update_coordinator',
        `lane=desk_version event=applied token=${token} version=${version || 'N/A'}`,
        'ui-runtime'
      );
    } catch (error) {
      if (!deskVersionReq.isCurrent(token)) return;
      logSm(
        'warn',
        'update_coordinator',
        `lane=desk_version event=error token=${token} message=${toErrorMessage(error)}`,
        'ui-runtime'
      );
      setDeskVersion('N/A');
    }
  }, [deskVersionReq]);

  const checkDeskUpdates = useCallback(async () => {
    const token = deskUpdateReq.begin();
    try {
      const info = await invoke<DeskUpdateInfo>('check_aether_desk_update');
      if (!deskUpdateReq.isCurrent(token)) {
        logSm('debug', 'update_coordinator', `lane=desk_update event=stale_discarded token=${token}`, 'ui-runtime');
        return;
      }
      logSm(
        'info',
        'update_coordinator',
        `lane=desk_update event=applied token=${token} available=${Boolean(info.update_available)} is_test=${Boolean(info.is_test)}`,
        'ui-runtime'
      );
      setDeskUpdateAvailable(Boolean(info.update_available));
      setDeskUpdateIsTest(Boolean(info.is_test));
      if (info.installed_version) setDeskVersion(info.installed_version);
    } catch (error) {
      if (!deskUpdateReq.isCurrent(token)) {
        logSm(
          'debug',
          'update_coordinator',
          `lane=desk_update event=stale_error_discarded token=${token}`,
          'ui-runtime'
        );
        return;
      }
      logSm(
        'error',
        'update_coordinator',
        `lane=desk_update event=error token=${token} message=${toErrorMessage(error)}`,
        'ui-runtime'
      );
      setDeskUpdateAvailable(false);
      setDeskUpdateIsTest(false);
    }
  }, [deskUpdateReq]);

  const checkDllUpdates = useCallback(
    async (settings: AppSettings) => {
      const token = dllUpdateReq.begin();
      try {
        if (settings.steam_path?.trim()) {
          const info = await invoke<DllUpdateInfo>('check_aether_dll_update');
          if (!dllUpdateReq.isCurrent(token)) {
            logSm('debug', 'update_coordinator', `lane=dll_update event=stale_discarded token=${token}`, 'ui-runtime');
            return;
          }
          logSm(
            'info',
            'update_coordinator',
            `lane=dll_update event=applied token=${token} available=${Boolean(info.update_available)} is_test=${Boolean(info.is_test)}`,
            'ui-runtime'
          );
          setDllUpdateAvailable(Boolean(info.update_available));
          setDllUpdateIsTest(Boolean(info.is_test));
        } else {
          if (!dllUpdateReq.isCurrent(token)) return;
          setDllUpdateAvailable(false);
          setDllUpdateIsTest(false);
        }
      } catch (error) {
        if (!dllUpdateReq.isCurrent(token)) {
          logSm(
            'debug',
            'update_coordinator',
            `lane=dll_update event=stale_error_discarded token=${token}`,
            'ui-runtime'
          );
          return;
        }
        logSm(
          'error',
          'update_coordinator',
          `lane=dll_update event=error token=${token} message=${toErrorMessage(error)}`,
          'ui-runtime'
        );
        setDllUpdateAvailable(false);
        setDllUpdateIsTest(false);
      }
    },
    [dllUpdateReq]
  );

  const checkSteamClientUpdate = useCallback(
    async (forceRefresh = false) => {
      const token = steamAdvisoryReq.begin();
      try {
        const advisory = await invoke<SteamUpdateAdvisory>('check_steam_client_update', { forceRefresh });
        if (!steamAdvisoryReq.isCurrent(token)) {
          logSm(
            'debug',
            'update_coordinator',
            `lane=steam_advisory event=stale_discarded token=${token}`,
            'ui-runtime'
          );
          return;
        }
        setSteamUpdateAdvisory(advisory ?? null);
        logSm(
          'debug',
          'update_coordinator',
          `lane=steam_advisory event=applied token=${token} state=${advisory?.state ?? 'none'}`,
          'ui-runtime'
        );
      } catch (error) {
        if (!steamAdvisoryReq.isCurrent(token)) {
          logSm(
            'debug',
            'update_coordinator',
            `lane=steam_advisory event=stale_error_discarded token=${token}`,
            'ui-runtime'
          );
          return;
        }
        logSm(
          'warn',
          'update_coordinator',
          `lane=steam_advisory event=error token=${token} message=${toErrorMessage(error)}`,
          'ui-runtime'
        );
        setSteamUpdateAdvisory(null);
      }
    },
    [steamAdvisoryReq]
  );

  const checkExternalToolUpdates = useCallback(async () => {
    const token = externalToolsReq.begin();
    try {
      const list = await invoke<ExternalToolStatus[]>('get_all_external_tools_status');
      if (!externalToolsReq.isCurrent(token)) return;
      const hasUpdate = Array.isArray(list) && list.some((item) => item.state === 'outdated');
      setExternalToolUpdateAvailable(hasUpdate);
      logSm(
        'debug',
        'update_coordinator',
        `lane=external_tools event=applied token=${token} available=${hasUpdate}`,
        'ui-runtime'
      );
    } catch (error) {
      if (!externalToolsReq.isCurrent(token)) return;
      logSm(
        'warn',
        'update_coordinator',
        `lane=external_tools event=error token=${token} message=${toErrorMessage(error)}`,
        'ui-runtime'
      );
      setExternalToolUpdateAvailable(false);
    }
  }, [externalToolsReq]);

  const checkAllUpdates = useCallback(async () => {
    const settings = await getSettings();
    await Promise.all([
      checkDeskUpdates(),
      checkDllUpdates(settings),
      checkExternalToolUpdates(),
      checkSteamClientUpdate(false),
    ]);
  }, [checkDeskUpdates, checkDllUpdates, checkExternalToolUpdates, checkSteamClientUpdate]);

  return {
    dllUpdateAvailable,
    deskVersion,
    deskUpdateAvailable,
    deskUpdateIsTest,
    dllUpdateIsTest,
    externalToolUpdateAvailable,
    steamUpdateAdvisory,
    loadDeskVersion,
    checkDeskUpdates,
    checkDllUpdates,
    checkExternalToolUpdates,
    checkSteamClientUpdate,
    checkAllUpdates,
  };
}
