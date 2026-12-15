import { useCallback, useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import {
  CLOUD_TRANSFER_PROGRESS_EVENT,
  type AppCloudState,
  type CloudConflictInfo,
  type CloudConflictResolution,
  type CloudStatusSnapshot,
  type CloudSyncScopeOverride,
  type CloudTransferProgress,
  type SafetyBackupInfo,
  type SyncRunResult,
} from '../types/cloud';
import {
  cloudBackupGame,
  cloudGetStatus,
  cloudListSafetyBackups,
  cloudRestoreGame,
  cloudRestoreSafetyBackup,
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
  refresh: () => Promise<void>;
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
  openConflict: (info: CloudConflictInfo) => void;
  resolveConflict: (resolution: CloudConflictResolution) => Promise<SyncRunResult | null>;
  dismissConflict: () => void;
  confirmSteamClose: () => Promise<void>;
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

  const refresh = useCallback(async () => {
    try {
      const snap = await cloudGetStatus();
      setStatus(snap);
    } catch {
      // Ignore when cloud status cannot be read in non-Tauri environments.
    }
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
    [onStatus, refresh]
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
    [onStatus, refresh]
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
    } else {
      await restoreSafetyBackup(action.appId, action.snapshotId, true);
    }
  }, [pendingSteamClose, restoreGame, restoreSafetyBackup]);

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
    refresh,
    getAppState,
    backupGame,
    restoreGame,
    openConflict: (info: CloudConflictInfo) => setConflict(info),
    resolveConflict,
    dismissConflict: () => setConflict(null),
    confirmSteamClose,
    cancelSteamClose: () => setPendingSteamClose(null),
    loadSafetyBackups,
    restoreSafetyBackup,
    syncAll,
  };
}
