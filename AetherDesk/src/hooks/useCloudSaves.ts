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
import { cloudGetStatus } from '../util/cloudApi';
import {
  INITIAL_STATE,
  cloudSavesReducer,
  type CloudOperationState,
  type PendingSteamCloseAction,
  type StatusNotifier,
} from './cloudSaves/cloudSavesState';
import { useCloudRemoteStatus } from './cloudSaves/useCloudRemoteStatus';
import { useCloudOperationRunner } from './cloudSaves/useCloudOperationRunner';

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

const CloudSavesContext = createContext<UseCloudSavesResult | null>(null);

function useCloudSavesController(onStatus?: StatusNotifier): UseCloudSavesResult {
  const [state, dispatch] = useReducer(cloudSavesReducer, INITIAL_STATE);
  const operationRef = useRef<CloudOperationState>(state.operation);
  operationRef.current = state.operation;
  const onStatusRef = useRef<StatusNotifier | undefined>(onStatus);
  onStatusRef.current = onStatus;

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

  const { refreshRemoteStatus, markAppSyncedInRemoteCache } = useCloudRemoteStatus(dispatch, notify);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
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
  }, []);

  const getAppState = useCallback(
    (appId: number) => state.status?.apps.find((entry) => entry.appId === appId),
    [state.status]
  );

  const {
    backupGame,
    restoreGame,
    smartSyncGame,
    resolveConflict,
    loadSafetyBackups,
    restoreSafetyBackup,
    confirmSteamClose,
    confirmRestoreSavesOnly,
    syncAll,
  } = useCloudOperationRunner({
    dispatch,
    operationRef,
    notify,
    refresh,
    markAppSyncedInRemoteCache,
  });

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
  const value = useCloudSavesController(onStatus);
  return createElement(CloudSavesContext.Provider, { value }, children);
}

export function useCloudSaves(): UseCloudSavesResult {
  const shared = useContext(CloudSavesContext);
  if (!shared) {
    throw new Error('useCloudSaves must be used inside CloudSavesProvider');
  }
  return shared;
}
