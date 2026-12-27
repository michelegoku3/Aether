import { useCallback, type Dispatch } from 'react';
import { useSingleFlight } from '../asyncState';
import { logSm } from '../../util/smLogger';
import type {
  CloudConflictResolution,
  CloudSyncScopeOverride,
  SafetyBackupInfo,
  SyncRunResult,
} from '../../types/cloud';
import {
  cloudBackupGame,
  cloudListSafetyBackups,
  cloudRestoreGame,
  cloudRestoreSafetyBackup,
  cloudSmartSyncGame,
  cloudSyncAll,
} from '../../util/cloudApi';
import { isCancelledError, toErrorMessage } from '../../util/errors';
import type {
  CloudOpKind,
  CloudOperationState,
  CloudSavesAction,
  PendingSteamCloseAction,
  StatusNotifier,
} from './cloudSavesState';

interface UseCloudOperationRunnerArgs {
  dispatch: Dispatch<CloudSavesAction>;
  operationRef: { current: CloudOperationState };
  notify: StatusNotifier;
  refresh: () => Promise<void>;
  markAppSyncedInRemoteCache: (appId: number, syncedAt: number | null) => void;
}

interface RunCloudOpOptions<T> {
  op: CloudOpKind;
  appId: number | null;
  fallbackValue: T;
  startAction?: CloudSavesAction;
  handleCancel?: boolean;
  onSteamRunning?: () => PendingSteamCloseAction;
  run: (markSettledInModal: () => void) => Promise<T>;
}

export function useCloudOperationRunner({
  dispatch,
  operationRef,
  notify,
  refresh,
  markAppSyncedInRemoteCache,
}: UseCloudOperationRunnerArgs) {
  const opFlight = useSingleFlight();

  const runCloudOp = useCallback(
    async <T>({
      op,
      appId,
      fallbackValue,
      startAction,
      handleCancel = false,
      onSteamRunning,
      run,
    }: RunCloudOpOptions<T>): Promise<T> => {
      const outcome = await opFlight.run(async () => {
        dispatch(startAction ?? { type: 'OP_START', op, appId });
        let settledInModal = false;
        const markSettledInModal = () => {
          settledInModal = true;
        };
        try {
          return await run(markSettledInModal);
        } catch (err) {
          if (handleCancel && isCancelledError(err)) {
            notify('Cloud sync cancelled.', 'info');
            return fallbackValue;
          }
          const msg = toErrorMessage(err);
          if (onSteamRunning && msg.startsWith('STEAM_RUNNING:')) {
            settledInModal = true;
            dispatch({
              type: 'OP_REQUIRE_STEAM_CLOSE',
              pending: onSteamRunning(),
            });
            return fallbackValue;
          }
          notify(msg, 'error');
          return fallbackValue;
        } finally {
          if (!settledInModal) {
            dispatch({ type: 'OP_FINISH' });
          }
        }
      });
      if (!outcome.ran) {
        const suffix = appId !== null ? ` app_id=${appId}` : '';
        logSm('info', 'cloud_saves', `event=rejected_busy op=${op}${suffix}`, 'ui-cloud');
        return fallbackValue;
      }
      return outcome.value;
    },
    [dispatch, notify, opFlight]
  );

  const finishSyncResult = useCallback(
    async (
      appId: number,
      result: SyncRunResult,
      fallbackMessage: string,
      allowConflict: boolean,
      markSettledInModal: () => void
    ): Promise<SyncRunResult> => {
      if (allowConflict && result.phase === 'conflict' && result.conflict) {
        markSettledInModal();
        dispatch({ type: 'OP_CONFLICT', conflict: result.conflict });
        notify('Cloud save conflict detected. Choose which version to keep.', 'info');
      } else {
        if (result.phase === 'synced' && (result.savesSynced || result.artifactsSynced)) {
          markAppSyncedInRemoteCache(appId, result.syncedAt);
        }
        notify(result.message || fallbackMessage, 'success');
      }
      await refresh();
      return result;
    },
    [dispatch, markAppSyncedInRemoteCache, notify, refresh]
  );

  const backupGame = useCallback(
    (appId: number, scopeOverride?: CloudSyncScopeOverride | null): Promise<SyncRunResult | null> =>
      runCloudOp<SyncRunResult | null>({
        op: 'backup',
        appId,
        fallbackValue: null,
        handleCancel: true,
        run: async (markSettledInModal) => {
          const result = await cloudBackupGame(appId, scopeOverride ?? null);
          return finishSyncResult(appId, result, 'Cloud backup completed.', true, markSettledInModal);
        },
      }),
    [finishSyncResult, runCloudOp]
  );

  const executeRestore = useCallback(
    (
      appId: number,
      options: {
        allowSteamKill: boolean;
        conflictResolution: CloudConflictResolution | null;
        scopeOverride: CloudSyncScopeOverride | null;
        fromConflict: boolean;
      }
    ): Promise<SyncRunResult | null> =>
      runCloudOp<SyncRunResult | null>({
        op: 'restore',
        appId,
        fallbackValue: null,
        startAction:
          options.fromConflict && options.conflictResolution
            ? { type: 'RESOLVE_CONFLICT_START', resolution: options.conflictResolution }
            : undefined,
        handleCancel: true,
        onSteamRunning: () => ({
          kind: 'restore',
          appId,
          conflictResolution: options.conflictResolution,
          scopeOverride: options.scopeOverride,
        }),
        run: async (markSettledInModal) => {
          const result = await cloudRestoreGame({
            appId,
            allowSteamKill: options.allowSteamKill,
            conflictResolution: options.conflictResolution,
            scopeOverride: options.scopeOverride,
          });
          return finishSyncResult(appId, result, 'Cloud restore completed.', false, markSettledInModal);
        },
      }),
    [finishSyncResult, runCloudOp]
  );

  const restoreGame = useCallback(
    (
      appId: number,
      options?: {
        allowSteamKill?: boolean;
        conflictResolution?: CloudConflictResolution | null;
        scopeOverride?: CloudSyncScopeOverride | null;
      }
    ) =>
      executeRestore(appId, {
        allowSteamKill: options?.allowSteamKill ?? false,
        conflictResolution: options?.conflictResolution ?? null,
        scopeOverride: options?.scopeOverride ?? null,
        fromConflict: false,
      }),
    [executeRestore]
  );

  const smartSyncGame = useCallback(
    (
      appId: number,
      options?: {
        allowSteamKill?: boolean;
        scopeOverride?: CloudSyncScopeOverride | null;
      }
    ): Promise<SyncRunResult | null> => {
      const allowSteamKill = options?.allowSteamKill ?? false;
      const scopeOverride = options?.scopeOverride ?? null;
      return runCloudOp<SyncRunResult | null>({
        op: 'smartSync',
        appId,
        fallbackValue: null,
        handleCancel: true,
        onSteamRunning: () => ({ kind: 'smartSync', appId, scopeOverride }),
        run: async (markSettledInModal) => {
          const result = await cloudSmartSyncGame({
            appId,
            allowSteamKill,
            scopeOverride,
          });
          return finishSyncResult(appId, result, 'Cloud sync completed.', true, markSettledInModal);
        },
      });
    },
    [finishSyncResult, runCloudOp]
  );

  const resolveConflict = useCallback(
    async (resolution: CloudConflictResolution): Promise<SyncRunResult | null> => {
      const current = operationRef.current;
      if (current.phase !== 'conflict') return null;
      const result = await executeRestore(current.conflict.appId, {
        allowSteamKill: false,
        conflictResolution: resolution,
        scopeOverride: null,
        fromConflict: true,
      });
      if (operationRef.current.phase === 'conflict') {
        dispatch({ type: 'RESOLVE_CONFLICT_CLEAR_CHOICE' });
      }
      return result;
    },
    [dispatch, executeRestore, operationRef]
  );

  const loadSafetyBackups = useCallback(
    async (appId: number): Promise<SafetyBackupInfo[]> => {
      try {
        const list = await cloudListSafetyBackups(appId);
        dispatch({ type: 'SAFETY_BACKUPS_LOADED', backups: list });
        return list;
      } catch {
        dispatch({ type: 'SAFETY_BACKUPS_LOADED', backups: [] });
        return [];
      }
    },
    [dispatch]
  );

  const restoreSafetyBackup = useCallback(
    (appId: number, snapshotId: string, allowSteamKill = false): Promise<boolean> =>
      runCloudOp<boolean>({
        op: 'safetyRestore',
        appId,
        fallbackValue: false,
        onSteamRunning: () => ({ kind: 'safety', appId, snapshotId }),
        run: async () => {
          await cloudRestoreSafetyBackup({ appId, snapshotId, allowSteamKill });
          notify(`Restored safety snapshot ${snapshotId}.`, 'success');
          await refresh();
          return true;
        },
      }),
    [notify, refresh, runCloudOp]
  );

  const confirmSteamClose = useCallback(async () => {
    const current = operationRef.current;
    if (current.phase !== 'awaitingSteamClose') return;
    const action = current.pending;
    dispatch({ type: 'CANCEL_STEAM_CLOSE' });
    if (action.kind === 'restore') {
      await restoreGame(action.appId, {
        allowSteamKill: true,
        conflictResolution: action.conflictResolution,
        scopeOverride: action.scopeOverride,
      });
    } else if (action.kind === 'smartSync') {
      await smartSyncGame(action.appId, {
        allowSteamKill: true,
        scopeOverride: action.scopeOverride,
      });
    } else {
      await restoreSafetyBackup(action.appId, action.snapshotId, true);
    }
  }, [dispatch, operationRef, restoreGame, restoreSafetyBackup, smartSyncGame]);

  const confirmRestoreSavesOnly = useCallback(
    async (fallbackScope?: CloudSyncScopeOverride) => {
      const current = operationRef.current;
      if (current.phase !== 'awaitingSteamClose') return;
      const action = current.pending;
      dispatch({ type: 'CANCEL_STEAM_CLOSE' });
      if (action.kind === 'safety') return;
      const baseScope = action.scopeOverride ?? fallbackScope;
      const savesOnlyScope: CloudSyncScopeOverride = {
        includeSaves: true,
        includeAchievements: false,
        includePlaytime: false,
        includeLuaManifests: baseScope?.includeLuaManifests ?? true,
      };
      if (action.kind === 'restore') {
        await restoreGame(action.appId, {
          allowSteamKill: false,
          conflictResolution: action.conflictResolution,
          scopeOverride: savesOnlyScope,
        });
      } else {
        await smartSyncGame(action.appId, {
          allowSteamKill: false,
          scopeOverride: savesOnlyScope,
        });
      }
    },
    [dispatch, operationRef, restoreGame, smartSyncGame]
  );

  const syncAll = useCallback(
    (): Promise<SyncRunResult[]> =>
      runCloudOp<SyncRunResult[]>({
        op: 'syncAll',
        appId: null,
        fallbackValue: [],
        run: async () => {
          const results = await cloudSyncAll();
          await refresh();
          notify(`Synced ${results.length} game(s).`, 'success');
          return results;
        },
      }),
    [notify, refresh, runCloudOp]
  );

  return {
    backupGame,
    restoreGame,
    smartSyncGame,
    resolveConflict,
    loadSafetyBackups,
    restoreSafetyBackup,
    confirmSteamClose,
    confirmRestoreSavesOnly,
    syncAll,
  };
}
