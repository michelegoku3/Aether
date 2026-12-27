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
import type { CloudOperationState, CloudSavesAction, StatusNotifier } from './cloudSavesState';

interface UseCloudOperationRunnerArgs {
  dispatch: Dispatch<CloudSavesAction>;
  operationRef: { current: CloudOperationState };
  notify: StatusNotifier;
  refresh: () => Promise<void>;
  markAppSyncedInRemoteCache: (appId: number, syncedAt: number | null) => void;
}

export function useCloudOperationRunner({
  dispatch,
  operationRef,
  notify,
  refresh,
  markAppSyncedInRemoteCache,
}: UseCloudOperationRunnerArgs) {
  const opFlight = useSingleFlight();

  const backupGame = useCallback(
    async (appId: number, scopeOverride?: CloudSyncScopeOverride | null): Promise<SyncRunResult | null> => {
      const outcome = await opFlight.run(async () => {
        dispatch({ type: 'OP_START', op: 'backup', appId });
        let settledInModal = false;
        try {
          const result = await cloudBackupGame(appId, scopeOverride ?? null);
          if (result.phase === 'conflict' && result.conflict) {
            settledInModal = true;
            dispatch({ type: 'OP_CONFLICT', conflict: result.conflict });
            notify('Cloud save conflict detected. Choose which version to keep.', 'info');
          } else {
            if (result.phase === 'synced' && (result.savesSynced || result.artifactsSynced)) {
              markAppSyncedInRemoteCache(appId, result.syncedAt);
            }
            notify(result.message || 'Cloud backup completed.', 'success');
          }
          await refresh();
          return result;
        } catch (err) {
          if (isCancelledError(err)) {
            notify('Cloud sync cancelled.', 'info');
            return null;
          }
          notify(toErrorMessage(err), 'error');
          return null;
        } finally {
          if (!settledInModal) {
            dispatch({ type: 'OP_FINISH' });
          }
        }
      });
      if (!outcome.ran) {
        logSm('info', 'cloud_saves', `event=rejected_busy op=backup app_id=${appId}`, 'ui-cloud');
        return null;
      }
      return outcome.value;
    },
    [dispatch, markAppSyncedInRemoteCache, notify, opFlight, refresh]
  );

  const executeRestore = useCallback(
    async (
      appId: number,
      options: {
        allowSteamKill: boolean;
        conflictResolution: CloudConflictResolution | null;
        scopeOverride: CloudSyncScopeOverride | null;
        fromConflict: boolean;
      }
    ): Promise<SyncRunResult | null> => {
      const outcome = await opFlight.run(async () => {
        if (options.fromConflict && options.conflictResolution) {
          dispatch({ type: 'RESOLVE_CONFLICT_START', resolution: options.conflictResolution });
        } else {
          dispatch({ type: 'OP_START', op: 'restore', appId });
        }
        let transitionedToSteamClose = false;
        try {
          const result = await cloudRestoreGame({
            appId,
            allowSteamKill: options.allowSteamKill,
            conflictResolution: options.conflictResolution,
            scopeOverride: options.scopeOverride,
          });
          if (result.phase === 'synced' && (result.savesSynced || result.artifactsSynced)) {
            markAppSyncedInRemoteCache(appId, result.syncedAt);
          }
          notify(result.message || 'Cloud restore completed.', 'success');
          await refresh();
          return result;
        } catch (err) {
          if (isCancelledError(err)) {
            notify('Cloud sync cancelled.', 'info');
            return null;
          }
          const msg = toErrorMessage(err);
          if (msg.startsWith('STEAM_RUNNING:')) {
            transitionedToSteamClose = true;
            dispatch({
              type: 'OP_REQUIRE_STEAM_CLOSE',
              pending: {
                kind: 'restore',
                appId,
                conflictResolution: options.conflictResolution,
                scopeOverride: options.scopeOverride,
              },
            });
            return null;
          }
          notify(msg, 'error');
          return null;
        } finally {
          if (!transitionedToSteamClose) {
            dispatch({ type: 'OP_FINISH' });
          }
        }
      });
      if (!outcome.ran) {
        logSm('info', 'cloud_saves', `event=rejected_busy op=restore app_id=${appId}`, 'ui-cloud');
        return null;
      }
      return outcome.value;
    },
    [dispatch, markAppSyncedInRemoteCache, notify, opFlight, refresh]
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
    async (
      appId: number,
      options?: {
        allowSteamKill?: boolean;
        scopeOverride?: CloudSyncScopeOverride | null;
      }
    ): Promise<SyncRunResult | null> => {
      const allowSteamKill = options?.allowSteamKill ?? false;
      const scopeOverride = options?.scopeOverride ?? null;
      const outcome = await opFlight.run(async () => {
        dispatch({ type: 'OP_START', op: 'smartSync', appId });
        let settledInModal = false;
        try {
          const result = await cloudSmartSyncGame({
            appId,
            allowSteamKill,
            scopeOverride,
          });
          if (result.phase === 'conflict' && result.conflict) {
            settledInModal = true;
            dispatch({ type: 'OP_CONFLICT', conflict: result.conflict });
            notify('Cloud save conflict detected. Choose which version to keep.', 'info');
          } else {
            if (result.phase === 'synced' && (result.savesSynced || result.artifactsSynced)) {
              markAppSyncedInRemoteCache(appId, result.syncedAt);
            }
            notify(result.message || 'Cloud sync completed.', 'success');
          }
          await refresh();
          return result;
        } catch (err) {
          if (isCancelledError(err)) {
            notify('Cloud sync cancelled.', 'info');
            return null;
          }
          const msg = toErrorMessage(err);
          if (msg.startsWith('STEAM_RUNNING:')) {
            settledInModal = true;
            dispatch({
              type: 'OP_REQUIRE_STEAM_CLOSE',
              pending: { kind: 'smartSync', appId, scopeOverride },
            });
            return null;
          }
          notify(msg, 'error');
          return null;
        } finally {
          if (!settledInModal) {
            dispatch({ type: 'OP_FINISH' });
          }
        }
      });
      if (!outcome.ran) {
        logSm('info', 'cloud_saves', `event=rejected_busy op=smartSync app_id=${appId}`, 'ui-cloud');
        return null;
      }
      return outcome.value;
    },
    [dispatch, markAppSyncedInRemoteCache, notify, opFlight, refresh]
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
    async (appId: number, snapshotId: string, allowSteamKill = false): Promise<boolean> => {
      const outcome = await opFlight.run(async () => {
        dispatch({ type: 'OP_START', op: 'safetyRestore', appId });
        let transitionedToSteamClose = false;
        try {
          await cloudRestoreSafetyBackup({ appId, snapshotId, allowSteamKill });
          notify(`Restored safety snapshot ${snapshotId}.`, 'success');
          await refresh();
          return true;
        } catch (err) {
          const msg = toErrorMessage(err);
          if (msg.startsWith('STEAM_RUNNING:')) {
            transitionedToSteamClose = true;
            dispatch({
              type: 'OP_REQUIRE_STEAM_CLOSE',
              pending: { kind: 'safety', appId, snapshotId },
            });
            return false;
          }
          notify(msg, 'error');
          return false;
        } finally {
          if (!transitionedToSteamClose) {
            dispatch({ type: 'OP_FINISH' });
          }
        }
      });
      if (!outcome.ran) {
        logSm('info', 'cloud_saves', `event=rejected_busy op=safetyRestore app_id=${appId}`, 'ui-cloud');
        return false;
      }
      return outcome.value;
    },
    [dispatch, notify, opFlight, refresh]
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

  const syncAll = useCallback(async (): Promise<SyncRunResult[]> => {
    const outcome = await opFlight.run(async () => {
      dispatch({ type: 'OP_START', op: 'syncAll', appId: null });
      try {
        const results = await cloudSyncAll();
        await refresh();
        notify(`Synced ${results.length} game(s).`, 'success');
        return results;
      } catch (err) {
        notify(toErrorMessage(err), 'error');
        return [];
      } finally {
        dispatch({ type: 'OP_FINISH' });
      }
    });
    if (!outcome.ran) {
      logSm('info', 'cloud_saves', 'event=rejected_busy op=syncAll', 'ui-cloud');
      return [];
    }
    return outcome.value;
  }, [dispatch, notify, opFlight, refresh]);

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
