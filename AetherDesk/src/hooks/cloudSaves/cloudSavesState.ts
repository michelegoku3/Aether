import { logSm } from '../../util/smLogger';
import type {
  CloudConflictInfo,
  CloudConflictResolution,
  CloudSyncScopeOverride,
  CloudTransferProgress,
  RemoteAppStatus,
  SafetyBackupInfo,
} from '../../types/cloud';

export type PendingSteamCloseAction =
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

export type CloudOpKind = 'backup' | 'restore' | 'smartSync' | 'safetyRestore' | 'syncAll';

/**
 * Mutually exclusive operation phases for cloud save workflows so impossible
 * combinations (e.g. an open conflict modal alongside a Steam-close prompt or
 * two concurrent single-game transfers) cannot be represented.
 */
export type CloudOperationState =
  | { phase: 'idle' }
  | { phase: 'running'; op: CloudOpKind; appId: number | null }
  | { phase: 'conflict'; conflict: CloudConflictInfo; resolvingChoice: CloudConflictResolution | null }
  | { phase: 'awaitingSteamClose'; pending: PendingSteamCloseAction };

export interface CloudSavesState {
  status: import('../../types/cloud').CloudStatusSnapshot | null;
  operation: CloudOperationState;
  progress: CloudTransferProgress | null;
  safetyBackups: SafetyBackupInfo[];
  remoteStatusByApp: Record<number, RemoteAppStatus>;
  checkingCloud: boolean;
}

export type CloudSavesAction =
  | { type: 'STATUS_LOADED'; status: import('../../types/cloud').CloudStatusSnapshot }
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

export type StatusNotifier = (message: string, type: 'success' | 'error' | 'info') => void;

export const INITIAL_STATE: CloudSavesState = {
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

export function cloudSavesReducer(state: CloudSavesState, action: CloudSavesAction): CloudSavesState {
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
