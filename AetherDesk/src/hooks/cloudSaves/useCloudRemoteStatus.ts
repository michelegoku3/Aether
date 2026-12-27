import { useCallback, useRef, type Dispatch } from 'react';
import { logSm } from '../../util/smLogger';
import type { RemoteAppStatus } from '../../types/cloud';
import { cloudFetchRemoteStatus } from '../../util/cloudApi';
import { toErrorMessage } from '../../util/errors';
import type { CloudSavesAction, StatusNotifier } from './cloudSavesState';

export function useCloudRemoteStatus(dispatch: Dispatch<CloudSavesAction>, notify: StatusNotifier) {
  // Separate the payload-freshness epoch from the in-flight counter so an
  // optimistic local mutation can discard a stale response without stranding
  // `checkingCloud` in `true`.
  const remoteStatusEpochRef = useRef(0);
  const remoteStatusInFlightRef = useRef(0);

  const refreshRemoteStatus = useCallback(async (): Promise<Record<number, RemoteAppStatus>> => {
    const epoch = ++remoteStatusEpochRef.current;
    remoteStatusInFlightRef.current += 1;
    dispatch({ type: 'REMOTE_CHECKING_CHANGED', checking: true });
    logSm(
      'debug',
      'cloud_remote_status',
      `start epoch=${epoch} in_flight=${remoteStatusInFlightRef.current}`,
      'ui-cloud'
    );
    try {
      const list = await cloudFetchRemoteStatus();
      const map: Record<number, RemoteAppStatus> = {};
      for (const item of list) {
        map[item.appId] = item;
      }
      if (epoch === remoteStatusEpochRef.current) {
        dispatch({ type: 'REMOTE_STATUS_REPLACED', map });
        logSm('debug', 'cloud_remote_status', `applied epoch=${epoch} entries=${list.length}`, 'ui-cloud');
      } else {
        logSm(
          'debug',
          'cloud_remote_status',
          `stale_discarded epoch=${epoch} current_epoch=${remoteStatusEpochRef.current}`,
          'ui-cloud'
        );
      }
      return map;
    } catch (err) {
      if (epoch === remoteStatusEpochRef.current) {
        logSm('warn', 'cloud_remote_status', `error epoch=${epoch} message=${toErrorMessage(err)}`, 'ui-cloud');
        notify(toErrorMessage(err), 'error');
      } else {
        logSm(
          'debug',
          'cloud_remote_status',
          `stale_error_discarded epoch=${epoch} current_epoch=${remoteStatusEpochRef.current}`,
          'ui-cloud'
        );
      }
      return {};
    } finally {
      remoteStatusInFlightRef.current = Math.max(0, remoteStatusInFlightRef.current - 1);
      if (remoteStatusInFlightRef.current === 0) {
        dispatch({ type: 'REMOTE_CHECKING_CHANGED', checking: false });
        logSm('debug', 'cloud_remote_status', `idle epoch=${epoch}`, 'ui-cloud');
      }
    }
  }, [dispatch, notify]);

  const markAppSyncedInRemoteCache = useCallback(
    (appId: number, syncedAt: number | null) => {
      const nextEpoch = ++remoteStatusEpochRef.current;
      logSm(
        'debug',
        'cloud_remote_status',
        `optimistic_sync app_id=${appId} epoch=${nextEpoch} in_flight=${remoteStatusInFlightRef.current}`,
        'ui-cloud'
      );
      dispatch({ type: 'REMOTE_APP_MARKED_SYNCED', appId, syncedAt });
    },
    [dispatch]
  );

  return { refreshRemoteStatus, markAppSyncedInRemoteCache };
}
