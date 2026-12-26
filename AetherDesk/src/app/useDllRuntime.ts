import { useCallback, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useLatestRequest, type AsyncState } from '../hooks/asyncState';
import { getSettings, type AppSettings } from '../hooks/useSettings';
import type { DllStatusInfo } from '../types/ui';
import { toErrorMessage } from '../util/errors';
import { logSm } from '../util/smLogger';

const NOT_INSTALLED: DllStatusInfo = {
  isInstalled: false,
  installedVersion: 'N/A',
  isSteamBlocked: false,
};

/** Owns the installed/blocked/version snapshot shown by the Aether panel. */
export function useDllRuntime() {
  const [state, setState] = useState<AsyncState<DllStatusInfo>>({ phase: 'idle' });
  const latestReq = useLatestRequest();

  const checkStatus = useCallback(
    async (preloadedSettings?: AppSettings) => {
      const token = latestReq.begin();
      setState((prev) => ({ phase: 'loading', data: 'data' in prev ? prev.data : undefined }));
      try {
        const settings = preloadedSettings ?? (await getSettings());
        if (!latestReq.isCurrent(token)) {
          logSm('debug', 'dll_runtime', `event=stale_discarded token=${token}`, 'ui-runtime');
          return;
        }
        if (!settings.steam_path?.trim()) return;

        // Status is a local read. The network update check belongs to
        // `useUpdateCoordinator` alone, so startup does not ask GitHub twice.
        const [isInstalled, isBlocked, installedVersion] = await Promise.all([
          invoke<boolean>('is_dll_installed'),
          invoke<boolean>('is_steam_blocked'),
          invoke<string>('get_installed_dll_version'),
        ]);
        if (!latestReq.isCurrent(token)) {
          logSm('debug', 'dll_runtime', `event=stale_discarded token=${token}`, 'ui-runtime');
          return;
        }
        const nextStatus: DllStatusInfo = {
          isInstalled,
          installedVersion: installedVersion || 'N/A',
          isSteamBlocked: isBlocked,
        };
        setState({ phase: 'ready', data: nextStatus });
        logSm(
          'debug',
          'dll_runtime',
          `event=applied token=${token} installed=${isInstalled} blocked=${isBlocked} version=${nextStatus.installedVersion}`,
          'ui-runtime'
        );
      } catch (error) {
        if (!latestReq.isCurrent(token)) {
          logSm('debug', 'dll_runtime', `event=stale_error_discarded token=${token}`, 'ui-runtime');
          return;
        }
        const message = toErrorMessage(error);
        logSm('error', 'dll_runtime', `event=error token=${token} message=${message}`, 'ui-runtime');
        setState({ phase: 'error', error: message, data: NOT_INSTALLED });
      }
    },
    [latestReq]
  );

  const status = state.phase === 'idle' ? NOT_INSTALLED : (state.data ?? NOT_INSTALLED);
  return { status, checkStatus };
}
