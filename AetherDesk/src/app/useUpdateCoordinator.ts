import { useCallback, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useLatestRequest, type LatestRequestGate } from '../hooks/asyncState';
import { getSettings, type AppSettings } from '../hooks/useSettings';
import type { SteamUpdateAdvisory } from '../types/steam';
import { toErrorMessage } from '../util/errors';
import { logSm } from '../util/smLogger';
import type { DeskUpdateInfo, DllUpdateInfo } from './types';

interface LaneOptions<T> {
  lane: string;
  req: LatestRequestGate;
  errorLevel: 'warn' | 'error';
  logStaleError?: boolean;
  run: () => Promise<T>;
  onSuccess: (value: T, token: number) => void;
  onError: () => void;
}

/** Owns Desk/DLL update availability, Steam client update advisory, and Desk version label. */
export function useUpdateCoordinator() {
  const [dllUpdateAvailable, setDllUpdateAvailable] = useState(false);
  const [deskVersion, setDeskVersion] = useState('…');
  const [deskUpdateAvailable, setDeskUpdateAvailable] = useState(false);
  const [deskUpdateIsTest, setDeskUpdateIsTest] = useState(false);
  const [dllUpdateIsTest, setDllUpdateIsTest] = useState(false);
  const [steamUpdateAdvisory, setSteamUpdateAdvisory] = useState<SteamUpdateAdvisory | null>(null);

  const deskVersionReq = useLatestRequest();
  const deskUpdateReq = useLatestRequest();
  const dllUpdateReq = useLatestRequest();
  const steamAdvisoryReq = useLatestRequest();

  const runLane = useCallback(
    async <T>({ lane, req, errorLevel, logStaleError = true, run, onSuccess, onError }: LaneOptions<T>) => {
      const token = req.begin();
      try {
        const value = await run();
        if (!req.isCurrent(token)) {
          logSm('debug', 'update_coordinator', `lane=${lane} event=stale_discarded token=${token}`, 'ui-runtime');
          return;
        }
        onSuccess(value, token);
      } catch (error) {
        if (!req.isCurrent(token)) {
          if (logStaleError) {
            logSm(
              'debug',
              'update_coordinator',
              `lane=${lane} event=stale_error_discarded token=${token}`,
              'ui-runtime'
            );
          }
          return;
        }
        logSm(
          errorLevel,
          'update_coordinator',
          `lane=${lane} event=error token=${token} message=${toErrorMessage(error)}`,
          'ui-runtime'
        );
        onError();
      }
    },
    []
  );

  const loadDeskVersion = useCallback(
    () =>
      runLane({
        lane: 'desk_version',
        req: deskVersionReq,
        errorLevel: 'warn',
        logStaleError: false,
        run: () => invoke<string>('get_desk_version'),
        onSuccess: (version, token) => {
          setDeskVersion(version || 'N/A');
          logSm(
            'debug',
            'update_coordinator',
            `lane=desk_version event=applied token=${token} version=${version || 'N/A'}`,
            'ui-runtime'
          );
        },
        onError: () => setDeskVersion('N/A'),
      }),
    [deskVersionReq, runLane]
  );

  const checkDeskUpdates = useCallback(
    () =>
      runLane({
        lane: 'desk_update',
        req: deskUpdateReq,
        errorLevel: 'error',
        run: () => invoke<DeskUpdateInfo>('check_aether_desk_update'),
        onSuccess: (info, token) => {
          logSm(
            'info',
            'update_coordinator',
            `lane=desk_update event=applied token=${token} available=${Boolean(info.update_available)} is_test=${Boolean(info.is_test)}`,
            'ui-runtime'
          );
          setDeskUpdateAvailable(Boolean(info.update_available));
          setDeskUpdateIsTest(Boolean(info.is_test));
          if (info.installed_version) setDeskVersion(info.installed_version);
        },
        onError: () => {
          setDeskUpdateAvailable(false);
          setDeskUpdateIsTest(false);
        },
      }),
    [deskUpdateReq, runLane]
  );

  const checkDllUpdates = useCallback(
    (settings: AppSettings) =>
      runLane({
        lane: 'dll_update',
        req: dllUpdateReq,
        errorLevel: 'error',
        run: () =>
          settings.steam_path?.trim()
            ? invoke<DllUpdateInfo>('check_aether_dll_update')
            : Promise.resolve<DllUpdateInfo | null>(null),
        onSuccess: (info, token) => {
          if (!info) {
            setDllUpdateAvailable(false);
            setDllUpdateIsTest(false);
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
        },
        onError: () => {
          setDllUpdateAvailable(false);
          setDllUpdateIsTest(false);
        },
      }),
    [dllUpdateReq, runLane]
  );

  const checkSteamClientUpdate = useCallback(
    (forceRefresh = false) =>
      runLane({
        lane: 'steam_advisory',
        req: steamAdvisoryReq,
        errorLevel: 'warn',
        run: () => invoke<SteamUpdateAdvisory>('check_steam_client_update', { forceRefresh }),
        onSuccess: (advisory, token) => {
          setSteamUpdateAdvisory(advisory ?? null);
          logSm(
            'debug',
            'update_coordinator',
            `lane=steam_advisory event=applied token=${token} state=${advisory?.state ?? 'none'}`,
            'ui-runtime'
          );
        },
        onError: () => setSteamUpdateAdvisory(null),
      }),
    [steamAdvisoryReq, runLane]
  );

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
