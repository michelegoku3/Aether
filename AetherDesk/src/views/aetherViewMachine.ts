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

function logTransition(event: AetherViewEvent, from: AetherViewState, to: AetherViewState, extra = ''): void {
  const suffix = extra ? ` ${extra}` : '';
  logSm('info', 'aether_view', `event=${event.type} from=${from.phase} to=${to.phase}${suffix}`, 'ui-aether');
}

function logRejected(event: AetherViewEvent, state: AetherViewState): AetherViewState {
  logSm('info', 'aether_view', `event=rejected_${event.type} phase=${state.phase}`, 'ui-aether');
  return state;
}

export function aetherViewReducer(state: AetherViewState, event: AetherViewEvent): AetherViewState {
  switch (event.type) {
    case 'OPEN_RESET_CONFIRM': {
      if (state.phase !== 'idle') return logRejected(event, state);
      const next: AetherViewState = { phase: 'resetPathConfirm' };
      logTransition(event, state, next);
      return next;
    }
    case 'CANCEL_RESET_CONFIRM': {
      if (state.phase !== 'resetPathConfirm') return state;
      const next: AetherViewState = { phase: 'idle' };
      logTransition(event, state, next);
      return next;
    }
    case 'OPEN_UNINSTALL_CONFIRM': {
      if (state.phase !== 'idle') return logRejected(event, state);
      const next: AetherViewState = { phase: 'uninstallConfirm', probing: false };
      logTransition(event, state, next);
      return next;
    }
    case 'UNINSTALL_PROBE_START': {
      if (state.phase !== 'uninstallConfirm' || state.probing) return logRejected(event, state);
      const next: AetherViewState = { phase: 'uninstallConfirm', probing: true };
      logTransition(event, state, next);
      return next;
    }
    case 'UNINSTALL_RESIDUALS_FOUND': {
      if (state.phase !== 'uninstallConfirm' || !state.probing) return logRejected(event, state);
      const next: AetherViewState = { phase: 'uninstallResetSteam', deleteUserData: event.deleteUserData };
      logTransition(event, state, next, `delete_user_data=${event.deleteUserData}`);
      return next;
    }
    case 'UNINSTALL_START_FINISH': {
      const allowed =
        (state.phase === 'uninstallConfirm' && state.probing) ||
        state.phase === 'uninstallResetSteam' ||
        (state.phase === 'steamGate' && state.action.kind === 'uninstallDesk');
      if (!allowed) return logRejected(event, state);
      const next: AetherViewState = { phase: 'runningAction', activeUpdate: null, action: 'uninstallDesk' };
      logTransition(event, state, next);
      return next;
    }
    case 'CANCEL_UNINSTALL': {
      if (state.phase === 'uninstallConfirm' && !state.probing) {
        const next: AetherViewState = { phase: 'idle' };
        logTransition(event, state, next);
        return next;
      }
      if (state.phase === 'uninstallResetSteam') {
        const next: AetherViewState = { phase: 'idle' };
        logTransition(event, state, next);
        return next;
      }
      return logRejected(event, state);
    }
    case 'START_DESK_UPDATE': {
      if (state.phase !== 'idle') return logRejected(event, state);
      const next: AetherViewState = { phase: 'runningDeskUpdate', kind: event.kind, showProgress: true };
      logTransition(event, state, next, `kind=${event.kind}`);
      return next;
    }
    case 'HIDE_DESK_PROGRESS': {
      if (state.phase !== 'runningDeskUpdate' || !state.showProgress) return state;
      const next: AetherViewState = { ...state, showProgress: false };
      logTransition(event, state, next, `kind=${state.kind}`);
      return next;
    }
    case 'PROBE_STEAM_START': {
      const allowed =
        state.phase === 'idle' ||
        (state.phase === 'resetPathConfirm' && event.action.kind === 'resetPath') ||
        (state.phase === 'uninstallResetSteam' && event.action.kind === 'uninstallDesk');
      if (!allowed) return logRejected(event, state);
      const next: AetherViewState = { phase: 'probingSteam', action: event.action };
      logTransition(event, state, next, `action=${event.action.kind}`);
      return next;
    }
    case 'STEAM_GATE_OPEN': {
      if (state.phase !== 'probingSteam') return logRejected(event, state);
      const next: AetherViewState = { phase: 'steamGate', action: state.action };
      logTransition(event, state, next, `action=${state.action.kind}`);
      return next;
    }
    case 'RUN_STEAM_ACTION': {
      if (state.phase !== 'probingSteam' && state.phase !== 'steamGate') return logRejected(event, state);
      const action = state.action;
      let next: AetherViewState;
      if (action.kind === 'syncSteam') {
        next = { phase: 'runningSteamSync', mode: action.mode };
      } else if (action.kind === 'installDll') {
        next = { phase: 'runningAction', activeUpdate: 'dll-update', action: action.kind };
      } else {
        next = { phase: 'runningAction', activeUpdate: null, action: action.kind };
      }
      logTransition(event, state, next, `action=${action.kind}`);
      return next;
    }
    case 'CANCEL_STEAM_GATE': {
      if (state.phase !== 'steamGate') return state;
      const next: AetherViewState = { phase: 'idle' };
      logTransition(event, state, next, `action=${state.action.kind}`);
      return next;
    }
    case 'FINISH': {
      if (state.phase === 'idle') return state;
      const next: AetherViewState = { phase: 'idle' };
      logTransition(event, state, next);
      return next;
    }
  }
}
