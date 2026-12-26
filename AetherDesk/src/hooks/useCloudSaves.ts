import {
  createContext,
  createElement,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useReducer,
  useRef,
  type ReactNode,
} from 'react';
import { listen } from '@tauri-apps/api/event';
import { useSingleFlight } from './asyncState';
import { logSm } from '../util/smLogger';
import {
  CLOUD_TRANSFER_PROGRESS_EVENT,
  type AppCloudState,
  type CloudConflictInfo,
  type CloudConflictResolution,
  type CloudStatusSnapshot,
  type CloudSyncScopeOverride,
  type CloudTransferProgress,
  type RemoteAppStatus,
  type SafetyBackupInfo,
  type SyncRunResult,
} from '../types/cloud';
import {
  cloudBackupGame,
  cloudFetchRemoteStatus,
  cloudGetStatus,
  cloudListSafetyBackups,
  cloudRestoreGame,
  cloudRestoreSafetyBackup,
  cloudSmartSyncGame,
  cloudSyncAll,
} from '../util/cloudApi';
import { isCancelledError, toErrorMessage } from '../util/errors';

type PendingSteamCloseAction =
  | {
      kind: 'restore';
      appId: number;
      conflictResolution: CloudConflictResolution | null;
      scopeOverride: CloudSyncScopeOverride | null;
    }
  | {
      kind: 'smartSync';
      appId: number;
      scopeOverride: CloudSyncScopeOverride | null;
    }
  | { kind: 'safety'; appId: number; snapshotId: string };

type CloudOpKind = 'backup' | 'restore' | 'smartSync' | 'safetyRestore' | 'syncAll';

/**
 * Mutually exclusive operation phases for cloud save workflows so impossible
 * combinations (e.g. an open conflict modal alongside a Steam-close prompt or
 * two concurrent single-game transfers) cannot be represented.
 */
type CloudOperationState =
  | { phase: 'idle' }
  | { phase: 'running'; op: CloudOpKind; appId: number | null }
  | { phase: 'conflict'; conflict: CloudConflictInfo; resolvingChoice: CloudConflictResolution | null }
  | { phase: 'awaitingSteamClose'; pending: PendingSteamCloseAction };

interface CloudSavesState {
  status: CloudStatusSnapshot | null;
  operation: CloudOperationState;
  progress: CloudTransferProgress | null;
  safetyBackups: SafetyBackupInfo[];
  remoteStatusByApp: Record<number, RemoteAppStatus>;
  checkingCloud: boolean;
}

type CloudSavesAction =
  | { type: 'STATUS_LOADED'; status: CloudStatusSnapshot }
  | { type: 'PROGRESS_UPDATED'; progress: CloudTransferProgress | null }
  | { type: 'SAFETY_BACKUPS_LOADED'; backups: SafetyBackupInfo[] }
  | { type: 'REMOTE_CHECKING_CHANGED'; checking: boolean }
  | { type: 'REMOTE_STATUS_REPLACED'; map: Record<number, RemoteAppStatus> }
  | { type: 'REMOTE_APP_MARKED_SYNCED'; appId: number; syncedAt: number | null }
  | { type: 'OP_START'; op: CloudOpKind; appId: number | null }
  | { type: 'OP_CONFLICT'; conflict: CloudConflictInfo }
  | { type: 'OP_REQUIRE_STEAM_CLOSE'; pending: PendingSteamCloseAction }
  | { type: 'OP_FINISH' }
  | { type: 'OPEN_CONFLICT'; conflict: CloudConflictInfo }
  | { type: 'RESOLVE_CONFLICT_START'; resolution: CloudConflictResolution }
  | { type: 'RESOLVE_CONFLICT_CLEAR_CHOICE' }
  | { type: 'DISMISS_CONFLICT' }
  | { type: 'CANCEL_STEAM_CLOSE' };

const INITIAL_STATE: CloudSavesState = {
  status: null,
  operation: { phase: 'idle' },
  progress: null,
  safetyBackups: [],
  remoteStatusByApp: {},
  checkingCloud: false,
};

function logOperationTransition(event: string, from: CloudOperationState, to: CloudOperationState, extra = ''): void {
  const suffix = extra ? ` ${extra}` : '';
  logSm('info', 'cloud_saves', `event=${event} from=${from.phase} to=${to.phase}${suffix}`, 'ui-cloud');
}

function cloudSavesReducer(state: CloudSavesState, action: CloudSavesAction): CloudSavesState {
  switch (action.type) {
    case 'STATUS_LOADED':
      return { ...state, status: action.status };
    case 'PROGRESS_UPDATED':
      return { ...state, progress: action.progress };
    case 'SAFETY_BACKUPS_LOADED':
      return { ...state, safetyBackups: action.backups };
    case 'REMOTE_CHECKING_CHANGED':
      return { ...state, checkingCloud: action.checking };
    case 'REMOTE_STATUS_REPLACED':
      return { ...state, remoteStatusByApp: action.map };
    case 'REMOTE_APP_MARKED_SYNCED': {
      const prevEntry = state.remoteStatusByApp[action.appId];
      return {
        ...state,
        remoteStatusByApp: {
          ...state.remoteStatusByApp,
          [action.appId]: {
            ...(prevEntry ?? {
              appId: action.appId,
              remoteMachineName: null,
              remoteMachineId: null,
              remoteFileCount: null,
              remoteTotalBytes: null,
              remoteSha256: null,
            }),
            appId: action.appId,
            status: 'upToDate',
            remoteUpdatedAt: action.syncedAt ?? prevEntry?.remoteUpdatedAt ?? null,
          },
        },
      };
    }
    case 'OP_START': {
      const nextOp: CloudOperationState = { phase: 'running', op: action.op, appId: action.appId };
      logOperationTransition(
        'op_start',
        state.operation,
        nextOp,
        `op=${action.op}${action.appId !== null ? ` app_id=${action.appId}` : ''}`
      );
      return { ...state, operation: nextOp, progress: null };
    }
    case 'OP_CONFLICT': {
      const nextOp: CloudOperationState = {
        phase: 'conflict',
        conflict: action.conflict,
        resolvingChoice: null,
      };
      logOperationTransition('op_conflict', state.operation, nextOp, `app_id=${action.conflict.appId}`);
      return { ...state, operation: nextOp, progress: null };
    }
    case 'OP_REQUIRE_STEAM_CLOSE': {
      const nextOp: CloudOperationState = { phase: 'awaitingSteamClose', pending: action.pending };
      logOperationTransition(
        'require_steam_close',
        state.operation,
        nextOp,
        `kind=${action.pending.kind} app_id=${action.pending.appId}`
      );
      return { ...state, operation: nextOp, progress: null };
    }
    case 'OP_FINISH': {
      if (state.operation.phase === 'idle') {
        return { ...state, progress: null };
      }
      const nextOp: CloudOperationState = { phase: 'idle' };
      logOperationTransition('op_finish', state.operation, nextOp);
      return { ...state, operation: nextOp, progress: null };
    }
    case 'OPEN_CONFLICT': {
      const nextOp: CloudOperationState = {
        phase: 'conflict',
        conflict: action.conflict,
        resolvingChoice: null,
      };
      logOperationTransition('open_conflict', state.operation, nextOp, `app_id=${action.conflict.appId}`);
      return { ...state, operation: nextOp };
    }
    case 'RESOLVE_CONFLICT_START': {
      if (state.operation.phase !== 'conflict') return state;
      const nextOp: CloudOperationState = {
        ...state.operation,
        resolvingChoice: action.resolution,
      };
      logOperationTransition(
        'resolve_conflict_start',
        state.operation,
        nextOp,
        `app_id=${state.operation.conflict.appId} choice=${action.resolution}`
      );
      return { ...state, operation: nextOp, progress: null };
    }
    case 'RESOLVE_CONFLICT_CLEAR_CHOICE': {
      if (state.operation.phase !== 'conflict') return state;
      const nextOp: CloudOperationState = {
        ...state.operation,
        resolvingChoice: null,
      };
      logOperationTransition(
        'resolve_conflict_reset',
        state.operation,
        nextOp,
        `app_id=${state.operation.conflict.appId}`
      );
      return { ...state, operation: nextOp, progress: null };
    }
    case 'DISMISS_CONFLICT': {
      if (state.operation.phase !== 'conflict') return state;
      const nextOp: CloudOperationState = { phase: 'idle' };
      logOperationTransition('dismiss_conflict', state.operation, nextOp);
      return { ...state, operation: nextOp };
    }
    case 'CANCEL_STEAM_CLOSE': {
      if (state.operation.phase !== 'awaitingSteamClose') return state;
      const nextOp: CloudOperationState = { phase: 'idle' };
      logOperationTransition('cancel_steam_close', state.operation, nextOp);
      return { ...state, operation: nextOp };
    }
  }
}

export interface UseCloudSavesResult {
  status: CloudStatusSnapshot | null;
  busy: boolean;
  activeAppId: number | null;
  progress: CloudTransferProgress | null;
  conflict: CloudConflictInfo | null;
  resolvingConflictChoice: CloudConflictResolution | null;
  pendingSteamClose: PendingSteamCloseAction | null;
  safetyBackups: SafetyBackupInfo[];
  remoteStatusByApp: Record<number, RemoteAppStatus>;
  checkingCloud: boolean;
  refresh: () => Promise<void>;
  refreshRemoteStatus: () => Promise<Record<number, RemoteAppStatus>>;
  getAppState: (appId: number) => AppCloudState | undefined;
  backupGame: (appId: number, scopeOverride?: CloudSyncScopeOverride | null) => Promise<SyncRunResult | null>;
  restoreGame: (
    appId: number,
    options?: {
      allowSteamKill?: boolean;
      conflictResolution?: CloudConflictResolution | null;
      scopeOverride?: CloudSyncScopeOverride | null;
    }
  ) => Promise<SyncRunResult | null>;
  smartSyncGame: (
    appId: number,
    options?: {
      allowSteamKill?: boolean;
      scopeOverride?: CloudSyncScopeOverride | null;
    }
  ) => Promise<SyncRunResult | null>;
  openConflict: (info: CloudConflictInfo) => void;
  resolveConflict: (resolution: CloudConflictResolution) => Promise<SyncRunResult | null>;
  dismissConflict: () => void;
  confirmSteamClose: () => Promise<void>;
  confirmRestoreSavesOnly: (fallbackScope?: CloudSyncScopeOverride) => Promise<void>;
  cancelSteamClose: () => void;
  loadSafetyBackups: (appId: number) => Promise<SafetyBackupInfo[]>;
  restoreSafetyBackup: (appId: number, snapshotId: string, allowSteamKill?: boolean) => Promise<boolean>;
  syncAll: () => Promise<SyncRunResult[]>;
}

type StatusNotifier = (message: string, type: 'success' | 'error' | 'info') => void;

const CloudSavesContext = createContext<UseCloudSavesResult | null>(null);

function useCloudSavesController(onStatus?: StatusNotifier, disabled = false): UseCloudSavesResult {
  const [state, dispatch] = useReducer(cloudSavesReducer, INITIAL_STATE);
  const opFlight = useSingleFlight();
  const operationRef = useRef<CloudOperationState>(state.operation);
  operationRef.current = state.operation;
  const onStatusRef = useRef<StatusNotifier | undefined>(onStatus);
  onStatusRef.current = onStatus;

  // Separate the payload-freshness epoch from the in-flight counter so an
  // optimistic local mutation can discard a stale response without stranding
  // `checkingCloud` in `true`.
  const remoteStatusEpochRef = useRef(0);
  const remoteStatusInFlightRef = useRef(0);

  const notify = useCallback((message: string, type: 'success' | 'error' | 'info') => {
    onStatusRef.current?.(message, type);
  }, []);

  const refresh = useCallback(async () => {
    try {
      const snap = await cloudGetStatus();
      dispatch({ type: 'STATUS_LOADED', status: snap });
    } catch {
      // Ignore when cloud status cannot be read in non-Tauri environments.
    }
  }, []);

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
  }, [notify]);

  const markAppSyncedInRemoteCache = useCallback((appId: number, syncedAt: number | null) => {
    const nextEpoch = ++remoteStatusEpochRef.current;
    logSm(
      'debug',
      'cloud_remote_status',
      `optimistic_sync app_id=${appId} epoch=${nextEpoch} in_flight=${remoteStatusInFlightRef.current}`,
      'ui-cloud'
    );
    dispatch({ type: 'REMOTE_APP_MARKED_SYNCED', appId, syncedAt });
  }, []);

  useEffect(() => {
    if (disabled) return;
    void refresh();
  }, [disabled, refresh]);

  useEffect(() => {
    if (disabled) return;
    let active = true;
    let unlisten: (() => void) | null = null;
    void listen<CloudTransferProgress>(CLOUD_TRANSFER_PROGRESS_EVENT, (event) => {
      if (!active) return;
      dispatch({ type: 'PROGRESS_UPDATED', progress: event.payload });
    })
      .then((fn) => {
        if (active) unlisten = fn;
        else fn();
      })
      .catch(() => {});

    return () => {
      active = false;
      if (unlisten) unlisten();
    };
  }, [disabled]);

  const getAppState = useCallback(
    (appId: number) => state.status?.apps.find((entry) => entry.appId === appId),
    [state.status]
  );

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
    [markAppSyncedInRemoteCache, notify, opFlight, refresh]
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
    [markAppSyncedInRemoteCache, notify, opFlight, refresh]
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
    [markAppSyncedInRemoteCache, notify, opFlight, refresh]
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
    [executeRestore]
  );

  const loadSafetyBackups = useCallback(async (appId: number): Promise<SafetyBackupInfo[]> => {
    try {
      const list = await cloudListSafetyBackups(appId);
      dispatch({ type: 'SAFETY_BACKUPS_LOADED', backups: list });
      return list;
    } catch {
      dispatch({ type: 'SAFETY_BACKUPS_LOADED', backups: [] });
      return [];
    }
  }, []);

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
    [notify, opFlight, refresh]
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
  }, [restoreGame, restoreSafetyBackup, smartSyncGame]);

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
    [restoreGame, smartSyncGame]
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
  }, [notify, opFlight, refresh]);

  const openConflict = useCallback((info: CloudConflictInfo) => {
    dispatch({ type: 'OPEN_CONFLICT', conflict: info });
  }, []);

  const dismissConflict = useCallback(() => {
    dispatch({ type: 'DISMISS_CONFLICT' });
  }, []);

  const cancelSteamClose = useCallback(() => {
    dispatch({ type: 'CANCEL_STEAM_CLOSE' });
  }, []);

  const busy =
    state.operation.phase === 'running' ||
    (state.operation.phase === 'conflict' && state.operation.resolvingChoice !== null);
  const activeAppId =
    state.operation.phase === 'running'
      ? state.operation.appId
      : state.operation.phase === 'conflict' && state.operation.resolvingChoice !== null
        ? state.operation.conflict.appId
        : null;
  const conflict = state.operation.phase === 'conflict' ? state.operation.conflict : null;
  const resolvingConflictChoice = state.operation.phase === 'conflict' ? state.operation.resolvingChoice : null;
  const pendingSteamClose = state.operation.phase === 'awaitingSteamClose' ? state.operation.pending : null;

  return useMemo(
    () => ({
      status: state.status,
      busy,
      activeAppId,
      progress: state.progress,
      conflict,
      resolvingConflictChoice,
      pendingSteamClose,
      safetyBackups: state.safetyBackups,
      remoteStatusByApp: state.remoteStatusByApp,
      checkingCloud: state.checkingCloud,
      refresh,
      refreshRemoteStatus,
      getAppState,
      backupGame,
      restoreGame,
      smartSyncGame,
      openConflict,
      resolveConflict,
      dismissConflict,
      confirmSteamClose,
      confirmRestoreSavesOnly,
      cancelSteamClose,
      loadSafetyBackups,
      restoreSafetyBackup,
      syncAll,
    }),
    [
      state.status,
      busy,
      activeAppId,
      state.progress,
      conflict,
      resolvingConflictChoice,
      pendingSteamClose,
      state.safetyBackups,
      state.remoteStatusByApp,
      state.checkingCloud,
      refresh,
      refreshRemoteStatus,
      getAppState,
      backupGame,
      restoreGame,
      smartSyncGame,
      openConflict,
      resolveConflict,
      dismissConflict,
      confirmSteamClose,
      confirmRestoreSavesOnly,
      cancelSteamClose,
      loadSafetyBackups,
      restoreSafetyBackup,
      syncAll,
    ]
  );
}

/**
 * Keeps cloud save sync state and transfer progress listeners alive across tab
 * switches so navigating away from BackupView never discards an in-flight sync.
 */
export function CloudSavesProvider({ children, onStatus }: { children: ReactNode; onStatus?: StatusNotifier }) {
  const value = useCloudSavesController(onStatus, false);
  return createElement(CloudSavesContext.Provider, { value }, children);
}

export function useCloudSaves(onStatus?: StatusNotifier): UseCloudSavesResult {
  const shared = useContext(CloudSavesContext);
  const local = useCloudSavesController(onStatus, Boolean(shared));
  return shared ?? local;
}
