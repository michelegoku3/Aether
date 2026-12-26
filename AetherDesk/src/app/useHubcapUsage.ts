import { useCallback, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useLatestRequest, type AsyncState } from '../hooks/asyncState';
import { getSettings, type AppSettings } from '../hooks/useSettings';
import { toErrorMessage } from '../util/errors';
import { logSm } from '../util/smLogger';
import type { HubcapRefreshOptions, HubcapUsage, HubcapUsageStats } from './types';

const EMPTY_USAGE: HubcapUsage = { usage: 0, limit: 25, hasKey: false, active: null };

/** Loads the Hubcap quota for the active or explicitly supplied API key. */
export function useHubcapUsage() {
  const [state, setState] = useState<AsyncState<HubcapUsage>>({ phase: 'idle' });
  const latestReq = useLatestRequest();

  const refresh = useCallback(
    async (forcedKey?: string, preloadedSettings?: AppSettings, options?: HubcapRefreshOptions) => {
      const token = latestReq.begin();
      setState((prev) => ({ phase: 'loading', data: 'data' in prev ? prev.data : undefined }));
      try {
        const key = forcedKey ?? (preloadedSettings ?? (await getSettings())).hubcap_api_key;
        if (!latestReq.isCurrent(token)) {
          logSm('debug', 'hubcap_usage', `event=stale_discarded token=${token}`, 'ui-runtime');
          return;
        }
        if (!key?.trim()) {
          setState({ phase: 'ready', data: EMPTY_USAGE });
          logSm('debug', 'hubcap_usage', `event=cleared token=${token}`, 'ui-runtime');
          return;
        }
        const stats = await invoke<HubcapUsageStats>('get_hubcap_usage', {
          apiKey: key,
          quiet: options?.quiet ?? false,
        });
        if (!latestReq.isCurrent(token)) {
          logSm('debug', 'hubcap_usage', `event=stale_discarded token=${token}`, 'ui-runtime');
          return;
        }
        const nextUsage: HubcapUsage = {
          usage: stats.usage,
          limit: stats.limit,
          hasKey: true,
          active: stats.active ?? null,
          reason: stats.reason,
          keyFingerprint: stats.keyFingerprint,
          quiet: options?.quiet ?? false,
        };
        setState({ phase: 'ready', data: nextUsage });
        logSm(
          'debug',
          'hubcap_usage',
          `event=applied token=${token} usage=${stats.usage}/${stats.limit} active=${String(stats.active ?? null)}`,
          'ui-runtime'
        );
      } catch (error) {
        if (!latestReq.isCurrent(token)) {
          logSm('debug', 'hubcap_usage', `event=stale_error_discarded token=${token}`, 'ui-runtime');
          return;
        }
        const message = toErrorMessage(error);
        logSm('error', 'hubcap_usage', `event=error token=${token} message=${message}`, 'ui-runtime');
        setState({ phase: 'error', error: message, data: EMPTY_USAGE });
      }
    },
    [latestReq]
  );

  const usage = state.phase === 'idle' ? EMPTY_USAGE : (state.data ?? EMPTY_USAGE);
  return { usage, refresh };
}
