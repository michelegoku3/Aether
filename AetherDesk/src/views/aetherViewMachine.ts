import type { ExternalToolId } from '../types/externalTools';
import type { ActiveUpdateKind } from '../types/ui';
import { logSm } from '../util/smLogger';

/**
 * A Steam-side operation waiting for the "close Steam?" decision. The same
 * operation is re-run with `allowSteamKill` once the user accepts, so the kill
 * and the write happen inside one backend command.
 */
export type SteamGatedAction =
  | { kind: 'installDll' }
  | { kind: 'uninstallDll' }
  | { kind: 'resetPath' }
  | { kind: 'blockSteamUpdates' }
  | { kind: 'unblockSteamUpdates' }
  | { kind: 'syncSteam'; mode: 'update' | 'downgrade' }
  | { kind: 'uninstallDesk'; deleteUserData: boolean };

/**
 * Mutually exclusive UI and execution phases for AetherView so two modals or
 * two destructive operations can never be active at the same time.
 */
export type AetherViewState =
  | { phase: 'idle' }
  | { phase: 'resetPathConfirm' }
  | { phase: 'uninstallConfirm'; probing: boolean }
  | { phase: 'uninstallResetSteam'; deleteUserData: boolean }
  | { phase: 'probingSteam'; action: SteamGatedAction }
  | { phase: 'steamGate'; action: SteamGatedAction }
  | { phase: 'runningDeskUpdate'; kind: 'desk-update' | 'desk-restore'; showProgress: boolean }
  | { phase: 'runningSteamSync'; mode: 'update' | 'downgrade' }
  | { phase: 'runningExternalTool'; toolId: ExternalToolId; mode: 'install' | 'uninstall' }
  | { phase: 'runningAction'; activeUpdate: ActiveUpdateKind | null; action: string };

export type AetherViewEvent =
  | { type: 'OPEN_RESET_CONFIRM' }
  | { type: 'CANCEL_RESET_CONFIRM' }
  | { type: 'OPEN_UNINSTALL_CONFIRM' }
  | { type: 'UNINSTALL_PROBE_START' }
  | { type: 'UNINSTALL_RESIDUALS_FOUND'; deleteUserData: boolean }
  | { type: 'UNINSTALL_START_FINISH' }
  | { type: 'CANCEL_UNINSTALL' }
  | { type: 'START_DESK_UPDATE'; kind: 'desk-update' | 'desk-restore' }
  | { type: 'HIDE_DESK_PROGRESS' }
  | { type: 'START_EXTERNAL_TOOL'; toolId: ExternalToolId; mode: 'install' | 'uninstall' }
  | { type: 'PROBE_STEAM_START'; action: SteamGatedAction }
  | { type: 'STEAM_GATE_OPEN' }
  | { type: 'RUN_STEAM_ACTION' }
  | { type: 'CANCEL_STEAM_GATE' }
  | { type: 'FINISH' };

export const INITIAL_AETHER_VIEW_STATE: AetherViewState = { phase: 'idle' };

export function isAetherViewLocked(state: AetherViewState): boolean {
  switch (state.phase) {
    case 'idle':
    case 'resetPathConfirm':
    case 'uninstallResetSteam':
      return false;
    case 'uninstallConfirm':
      return state.probing;
    case 'probingSteam':
    case 'steamGate':
    case 'runningDeskUpdate':
    case 'runningSteamSync':
    case 'runningExternalTool':
    case 'runningAction':
      return true;
  }
}

export function getActiveUpdate(state: AetherViewState): ActiveUpdateKind | null {
  switch (state.phase) {
    case 'runningDeskUpdate':
      return state.kind;
    case 'runningSteamSync':
      return state.mode === 'update' ? 'steam-update' : 'steam-downgrade';
    case 'runningAction':
      return state.activeUpdate;
    default:
      return null;
  }
}

function transitionExtra(prev: AetherViewState, event: AetherViewEvent): string {
  switch (event.type) {
    case 'UNINSTALL_RESIDUALS_FOUND':
      return `delete_user_data=${event.deleteUserData}`;
    case 'START_DESK_UPDATE':
      return `kind=${event.kind}`;
    case 'START_EXTERNAL_TOOL':
      return `tool=${event.toolId} mode=${event.mode}`;
    case 'HIDE_DESK_PROGRESS':
      return prev.phase === 'runningDeskUpdate' ? `kind=${prev.kind}` : '';
    case 'PROBE_STEAM_START':
      return `action=${event.action.kind}`;
    case 'STEAM_GATE_OPEN':
      return prev.phase === 'probingSteam' ? `action=${prev.action.kind}` : '';
    case 'RUN_STEAM_ACTION':
      return prev.phase === 'probingSteam' || prev.phase === 'steamGate' ? `action=${prev.action.kind}` : '';
    case 'CANCEL_STEAM_GATE':
      return prev.phase === 'steamGate' ? `action=${prev.action.kind}` : '';
    default:
      return '';
  }
}

/**
 * Logs a state machine transition outside the pure reducer so React
 * double-invocations and synchronous preview checks never emit duplicate lines.
 */
export function logAetherViewTransition(prev: AetherViewState, event: AetherViewEvent, next: AetherViewState): void {
  if (next !== prev) {
    const extra = transitionExtra(prev, event);
    const suffix = extra ? ` ${extra}` : '';
    logSm('info', 'aether_view', `event=${event.type} from=${prev.phase} to=${next.phase}${suffix}`, 'ui-aether');
    return;
  }
  switch (event.type) {
    case 'CANCEL_RESET_CONFIRM':
    case 'HIDE_DESK_PROGRESS':
    case 'CANCEL_STEAM_GATE':
    case 'FINISH':
      return;
    default:
      logSm('info', 'aether_view', `event=rejected_${event.type} phase=${prev.phase}`, 'ui-aether');
  }
}

export function aetherViewReducer(state: AetherViewState, event: AetherViewEvent): AetherViewState {
  switch (event.type) {
    case 'OPEN_RESET_CONFIRM': {
      if (state.phase !== 'idle') return state;
      return { phase: 'resetPathConfirm' };
    }
    case 'CANCEL_RESET_CONFIRM': {
      if (state.phase !== 'resetPathConfirm') return state;
      return { phase: 'idle' };
    }
    case 'OPEN_UNINSTALL_CONFIRM': {
      if (state.phase !== 'idle') return state;
      return { phase: 'uninstallConfirm', probing: false };
    }
    case 'UNINSTALL_PROBE_START': {
      if (state.phase !== 'uninstallConfirm' || state.probing) return state;
      return { phase: 'uninstallConfirm', probing: true };
    }
    case 'UNINSTALL_RESIDUALS_FOUND': {
      if (state.phase !== 'uninstallConfirm' || !state.probing) return state;
      return { phase: 'uninstallResetSteam', deleteUserData: event.deleteUserData };
    }
    case 'UNINSTALL_START_FINISH': {
      const allowed =
        (state.phase === 'uninstallConfirm' && state.probing) ||
        state.phase === 'uninstallResetSteam' ||
        (state.phase === 'steamGate' && state.action.kind === 'uninstallDesk');
      if (!allowed) return state;
      return { phase: 'runningAction', activeUpdate: null, action: 'uninstallDesk' };
    }
    case 'CANCEL_UNINSTALL': {
      if (state.phase === 'uninstallConfirm' && !state.probing) {
        return { phase: 'idle' };
      }
      if (state.phase === 'uninstallResetSteam') {
        return { phase: 'idle' };
      }
      return state;
    }
    case 'START_DESK_UPDATE': {
      if (state.phase !== 'idle') return state;
      return { phase: 'runningDeskUpdate', kind: event.kind, showProgress: true };
    }
    case 'HIDE_DESK_PROGRESS': {
      if (state.phase !== 'runningDeskUpdate' || !state.showProgress) return state;
      return { ...state, showProgress: false };
    }
    case 'START_EXTERNAL_TOOL': {
      if (state.phase !== 'idle') return state;
      return { phase: 'runningExternalTool', toolId: event.toolId, mode: event.mode };
    }
    case 'PROBE_STEAM_START': {
      const allowed =
        state.phase === 'idle' ||
        (state.phase === 'resetPathConfirm' && event.action.kind === 'resetPath') ||
        (state.phase === 'uninstallResetSteam' && event.action.kind === 'uninstallDesk');
      if (!allowed) return state;
      return { phase: 'probingSteam', action: event.action };
    }
    case 'STEAM_GATE_OPEN': {
      if (state.phase !== 'probingSteam') return state;
      return { phase: 'steamGate', action: state.action };
    }
    case 'RUN_STEAM_ACTION': {
      if (state.phase !== 'probingSteam' && state.phase !== 'steamGate') return state;
      const action = state.action;
      if (action.kind === 'syncSteam') {
        return { phase: 'runningSteamSync', mode: action.mode };
      }
      if (action.kind === 'installDll') {
        return { phase: 'runningAction', activeUpdate: 'dll-update', action: action.kind };
      }
      return { phase: 'runningAction', activeUpdate: null, action: action.kind };
    }
    case 'CANCEL_STEAM_GATE': {
      if (state.phase !== 'steamGate') return state;
      return { phase: 'idle' };
    }
    case 'FINISH': {
      if (state.phase === 'idle') return state;
      return { phase: 'idle' };
    }
  }
}
