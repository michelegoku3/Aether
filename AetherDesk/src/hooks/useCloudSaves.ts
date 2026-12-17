import { useCallback, useEffect, useRef, useState } from 'react';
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

export function useCloudSaves(
  onStatus?: (message: string, type: 'success' | 'error' | 'info') => void
): UseCloudSavesResult {
  const [status, setStatus] = useState<CloudStatusSnapshot | null>(null);
  const [busy, setBusy] = useState(false);
  const [activeAppId, setActiveAppId] = useState<number | null>(null);
  const [progress, setProgress] = useState<CloudTransferProgress | null>(null);
  const [conflict, setConflict] = useState<CloudConflictInfo | null>(null);
  const [resolvingConflictChoice, setResolvingConflictChoice] = useState<CloudConflictResolution | null>(null);
  const [pendingSteamClose, setPendingSteamClose] = useState<PendingSteamCloseAction | null>(null);
  const [safetyBackups, setSafetyBackups] = useState<SafetyBackupInfo[]>([]);
  const [remoteStatusByApp, setRemoteStatusByApp] = useState<Record<number, RemoteAppStatus>>({});
  const [checkingCloud, setCheckingCloud] = useState(false);
  // Separate the payload-freshness epoch from the in-flight counter so an
  // optimistic local mutation can discard a stale response without stranding
  // `checkingCloud` in `true`.
  const remoteStatusEpochRef = useRef(0);
  const remoteStatusInFlightRef = useRef(0);

  const refresh = useCallback(async () => {
    try {
      const snap = await cloudGetStatus();
      setStatus(snap);
    } catch {
      // Ignore when cloud status cannot be read in non-Tauri environments.
    }
  }, []);

  const refreshRemoteStatus = useCallback(async (): Promise<Record<number, RemoteAppStatus>> => {
    const epoch = ++remoteStatusEpochRef.current;
    remoteStatusInFlightRef.current += 1;
    setCheckingCloud(true);
    console.debug(`[sm=cloud_remote_status] start epoch=${epoch} in_flight=${remoteStatusInFlightRef.current}`);
    try {
      const list = await cloudFetchRemoteStatus();
      const map: Record<number, RemoteAppStatus> = {};
      for (const item of list) {
        map[item.appId] = item;
      }
      if (epoch === remoteStatusEpochRef.current) {
        setRemoteStatusByApp(map);
        console.debug(`[sm=cloud_remote_status] applied epoch=${epoch} entries=${list.length}`);
      } else {
        console.debug(
          `[sm=cloud_remote_status] stale_discarded epoch=${epoch} current_epoch=${remoteStatusEpochRef.current}`
        );
      }
      return map;
    } catch (err) {
      if (epoch === remoteStatusEpochRef.current) {
        console.warn(`[sm=cloud_remote_status] error epoch=${epoch} message=${toErrorMessage(err)}`);
        onStatus?.(toErrorMessage(err), 'error');
      } else {
        console.debug(
          `[sm=cloud_remote_status] stale_error_discarded epoch=${epoch} current_epoch=${remoteStatusEpochRef.current}`
        );
      }
      return {};
    } finally {
      remoteStatusInFlightRef.current = Math.max(0, remoteStatusInFlightRef.current - 1);
      if (remoteStatusInFlightRef.current === 0) {
        setCheckingCloud(false);
        console.debug(`[sm=cloud_remote_status] idle epoch=${epoch}`);
      }
    }
  }, [onStatus]);

  const markAppSyncedInRemoteCache = useCallback((appId: number, syncedAt: number | null) => {
    const nextEpoch = ++remoteStatusEpochRef.current;
    console.debug(
      `[sm=cloud_remote_status] optimistic_sync app_id=${appId} epoch=${nextEpoch} in_flight=${remoteStatusInFlightRef.current}`
    );
    setRemoteStatusByApp((prev) => ({
      ...prev,
      [appId]: {
        ...(prev[appId] ?? {
          appId,
          remoteMachineName: null,
          remoteMachineId: null,
          remoteFileCount: null,
          remoteTotalBytes: null,
          remoteSha256: null,
        }),
        appId,
        status: 'upToDate',
        remoteUpdatedAt: syncedAt ?? prev[appId]?.remoteUpdatedAt ?? null,
      },
    }));
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;
    void listen<CloudTransferProgress>(CLOUD_TRANSFER_PROGRESS_EVENT, (event) => {
      if (!active) return;
      setProgress(event.payload);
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

  const getAppState = useCallback((appId: number) => status?.apps.find((entry) => entry.appId === appId), [status]);

  const backupGame = useCallback(
    async (appId: number, scopeOverride?: CloudSyncScopeOverride | null): Promise<SyncRunResult | null> => {
      setBusy(true);
      setActiveAppId(appId);
      setProgress(null);
      try {
        const result = await cloudBackupGame(appId, scopeOverride ?? null);
        if (result.phase === 'conflict' && result.conflict) {
          setConflict(result.conflict);
          onStatus?.('Cloud save conflict detected. Choose which version to keep.', 'info');
        } else {
          if (result.phase === 'synced' && (result.savesSynced || result.artifactsSynced)) {
            markAppSyncedInRemoteCache(appId, result.syncedAt);
          }
          onStatus?.(result.message || 'Cloud backup completed.', 'success');
        }
        await refresh();
        return result;
      } catch (err) {
        if (isCancelledError(err)) {
          onStatus?.('Cloud sync cancelled.', 'info');
          return null;
        }
        onStatus?.(toErrorMessage(err), 'error');
        return null;
      } finally {
        setBusy(false);
        setActiveAppId(null);
        setProgress(null);
      }
    },
    [markAppSyncedInRemoteCache, onStatus, refresh]
  );

  const restoreGame = useCallback(
    async (
      appId: number,
      options?: {
        allowSteamKill?: boolean;
        conflictResolution?: CloudConflictResolution | null;
        scopeOverride?: CloudSyncScopeOverride | null;
      }
    ): Promise<SyncRunResult | null> => {
      const allowSteamKill = options?.allowSteamKill ?? false;
      const conflictResolution = options?.conflictResolution ?? null;
      const scopeOverride = options?.scopeOverride ?? null;
      setBusy(true);
      setActiveAppId(appId);
      setProgress(null);
      try {
        const result = await cloudRestoreGame({
          appId,
          allowSteamKill,
          conflictResolution,
          scopeOverride,
        });
        setConflict(null);
        if (result.phase === 'synced' && (result.savesSynced || result.artifactsSynced)) {
          markAppSyncedInRemoteCache(appId, result.syncedAt);
        }
        onStatus?.(result.message || 'Cloud restore completed.', 'success');
        await refresh();
        return result;
      } catch (err) {
        if (isCancelledError(err)) {
          onStatus?.('Cloud sync cancelled.', 'info');
          return null;
        }
        const msg = toErrorMessage(err);
        if (msg.startsWith('STEAM_RUNNING:')) {
          setConflict(null);
          setPendingSteamClose({ kind: 'restore', appId, conflictResolution, scopeOverride });
          return null;
        }
        onStatus?.(msg, 'error');
        return null;
      } finally {
        setBusy(false);
        setActiveAppId(null);
        setProgress(null);
      }
    },
    [markAppSyncedInRemoteCache, onStatus, refresh]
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
      setBusy(true);
      setActiveAppId(appId);
      setProgress(null);
      try {
        const result = await cloudSmartSyncGame({
          appId,
          allowSteamKill,
          scopeOverride,
        });
        if (result.phase === 'conflict' && result.conflict) {
          setConflict(result.conflict);
          onStatus?.('Cloud save conflict detected. Choose which version to keep.', 'info');
        } else {
          setConflict(null);
          if (result.phase === 'synced' && (result.savesSynced || result.artifactsSynced)) {
            markAppSyncedInRemoteCache(appId, result.syncedAt);
          }
          onStatus?.(result.message || 'Cloud sync completed.', 'success');
        }
        await refresh();
        return result;
      } catch (err) {
        if (isCancelledError(err)) {
          onStatus?.('Cloud sync cancelled.', 'info');
          return null;
        }
        const msg = toErrorMessage(err);
        if (msg.startsWith('STEAM_RUNNING:')) {
          setConflict(null);
          setPendingSteamClose({ kind: 'smartSync', appId, scopeOverride });
          return null;
        }
        onStatus?.(msg, 'error');
        return null;
      } finally {
        setBusy(false);
        setActiveAppId(null);
        setProgress(null);
      }
    },
    [markAppSyncedInRemoteCache, onStatus, refresh]
  );

  const resolveConflict = useCallback(
    async (resolution: CloudConflictResolution): Promise<SyncRunResult | null> => {
      if (!conflict) return null;
      setResolvingConflictChoice(resolution);
      try {
        return await restoreGame(conflict.appId, { allowSteamKill: false, conflictResolution: resolution });
      } finally {
        setResolvingConflictChoice(null);
      }
    },
    [conflict, restoreGame]
  );

  const loadSafetyBackups = useCallback(async (appId: number): Promise<SafetyBackupInfo[]> => {
    try {
      const list = await cloudListSafetyBackups(appId);
      setSafetyBackups(list);
      return list;
    } catch {
      setSafetyBackups([]);
      return [];
    }
  }, []);

  const restoreSafetyBackup = useCallback(
    async (appId: number, snapshotId: string, allowSteamKill = false): Promise<boolean> => {
      setBusy(true);
      try {
        await cloudRestoreSafetyBackup({ appId, snapshotId, allowSteamKill });
        onStatus?.(`Restored safety snapshot ${snapshotId}.`, 'success');
        await refresh();
        return true;
      } catch (err) {
        const msg = toErrorMessage(err);
        if (msg.startsWith('STEAM_RUNNING:')) {
          setPendingSteamClose({ kind: 'safety', appId, snapshotId });
          return false;
        }
        onStatus?.(msg, 'error');
        return false;
      } finally {
        setBusy(false);
      }
    },
    [onStatus, refresh]
  );

  const confirmSteamClose = useCallback(async () => {
    const action = pendingSteamClose;
    setPendingSteamClose(null);
    if (!action) return;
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
  }, [pendingSteamClose, restoreGame, restoreSafetyBackup, smartSyncGame]);

  const confirmRestoreSavesOnly = useCallback(
    async (fallbackScope?: CloudSyncScopeOverride) => {
      const action = pendingSteamClose;
      setPendingSteamClose(null);
      if (!action || action.kind === 'safety') return;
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
    [pendingSteamClose, restoreGame, smartSyncGame]
  );

  const syncAll = useCallback(async (): Promise<SyncRunResult[]> => {
    setBusy(true);
    try {
      const results = await cloudSyncAll();
      await refresh();
      onStatus?.(`Synced ${results.length} game(s).`, 'success');
      return results;
    } catch (err) {
      onStatus?.(toErrorMessage(err), 'error');
      return [];
    } finally {
      setBusy(false);
    }
  }, [onStatus, refresh]);

  return {
    status,
    busy,
    activeAppId,
    progress,
    conflict,
    resolvingConflictChoice,
    pendingSteamClose,
    safetyBackups,
    remoteStatusByApp,
    checkingCloud,
    refresh,
    refreshRemoteStatus,
    getAppState,
    backupGame,
    restoreGame,
    smartSyncGame,
    openConflict: (info: CloudConflictInfo) => setConflict(info),
    resolveConflict,
    dismissConflict: () => setConflict(null),
    confirmSteamClose,
    confirmRestoreSavesOnly,
    cancelSteamClose: () => setPendingSteamClose(null),
    loadSafetyBackups,
    restoreSafetyBackup,
    syncAll,
  };
}
