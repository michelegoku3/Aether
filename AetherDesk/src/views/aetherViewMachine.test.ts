import { describe, expect, it, vi } from 'vitest';
import {
  INITIAL_AETHER_VIEW_STATE,
  aetherViewReducer,
  getActiveUpdate,
  isAetherViewLocked,
  logAetherViewTransition,
} from './aetherViewMachine';

describe('aetherViewMachine', () => {
  it('enforces mutually exclusive modals and rejects opening another modal while one is open', () => {
    const inReset = aetherViewReducer(INITIAL_AETHER_VIEW_STATE, { type: 'OPEN_RESET_CONFIRM' });
    expect(inReset.phase).toBe('resetPathConfirm');
    expect(isAetherViewLocked(inReset)).toBe(false);

    // Cannot open Uninstall modal while Reset Path confirm is open.
    const rejected = aetherViewReducer(inReset, { type: 'OPEN_UNINSTALL_CONFIRM' });
    expect(rejected).toBe(inReset);

    // Confirming Reset Path transitions cleanly into probingSteam and locks the UI.
    const probing = aetherViewReducer(inReset, {
      type: 'PROBE_STEAM_START',
      action: { kind: 'resetPath' },
    });
    expect(probing.phase).toBe('probingSteam');
    expect(isAetherViewLocked(probing)).toBe(true);
  });

  it('tracks desk update progress hiding and activeUpdate without leaking lock state', () => {
    const running = aetherViewReducer(INITIAL_AETHER_VIEW_STATE, {
      type: 'START_DESK_UPDATE',
      kind: 'desk-update',
    });
    expect(running).toEqual({ phase: 'runningDeskUpdate', kind: 'desk-update', showProgress: true });
    expect(isAetherViewLocked(running)).toBe(true);
    expect(getActiveUpdate(running)).toBe('desk-update');

    // Starting a Steam sync while a desk update is running must be rejected.
    const rejected = aetherViewReducer(running, {
      type: 'PROBE_STEAM_START',
      action: { kind: 'syncSteam', mode: 'downgrade' },
    });
    expect(rejected).toBe(running);

    const hidden = aetherViewReducer(running, { type: 'HIDE_DESK_PROGRESS' });
    expect(hidden).toEqual({ phase: 'runningDeskUpdate', kind: 'desk-update', showProgress: false });
    expect(isAetherViewLocked(hidden)).toBe(true);

    const finished = aetherViewReducer(hidden, { type: 'FINISH' });
    expect(finished).toEqual({ phase: 'idle' });
    expect(isAetherViewLocked(finished)).toBe(false);
    expect(getActiveUpdate(finished)).toBeNull();
  });

  it('locks during uninstall residual probe and cannot be cancelled mid-probe', () => {
    const opened = aetherViewReducer(INITIAL_AETHER_VIEW_STATE, { type: 'OPEN_UNINSTALL_CONFIRM' });
    expect(isAetherViewLocked(opened)).toBe(false);

    const probing = aetherViewReducer(opened, { type: 'UNINSTALL_PROBE_START' });
    expect(isAetherViewLocked(probing)).toBe(true);

    // Cancel while probing is ignored.
    expect(aetherViewReducer(probing, { type: 'CANCEL_UNINSTALL' })).toBe(probing);

    // Residuals found unlocks UI and moves to resetSteam confirmation.
    const resetStep = aetherViewReducer(probing, {
      type: 'UNINSTALL_RESIDUALS_FOUND',
      deleteUserData: true,
    });
    expect(resetStep).toEqual({ phase: 'uninstallResetSteam', deleteUserData: true });
    expect(isAetherViewLocked(resetStep)).toBe(false);
  });

  it('maps steam-gated actions into runningSteamSync or runningAction with proper activeUpdate', () => {
    const probingSync = aetherViewReducer(INITIAL_AETHER_VIEW_STATE, {
      type: 'PROBE_STEAM_START',
      action: { kind: 'syncSteam', mode: 'downgrade' },
    });
    const gated = aetherViewReducer(probingSync, { type: 'STEAM_GATE_OPEN' });
    expect(gated.phase).toBe('steamGate');
    expect(isAetherViewLocked(gated)).toBe(true);

    const runningSync = aetherViewReducer(gated, { type: 'RUN_STEAM_ACTION' });
    expect(runningSync).toEqual({ phase: 'runningSteamSync', mode: 'downgrade' });
    expect(getActiveUpdate(runningSync)).toBe('steam-downgrade');

    const cancelled = aetherViewReducer(gated, { type: 'CANCEL_STEAM_GATE' });
    expect(cancelled).toEqual({ phase: 'idle' });
    expect(isAetherViewLocked(cancelled)).toBe(false);
  });

  it('keeps the reducer pure and emits exactly one log per transition or rejection', () => {
    const infoSpy = vi.spyOn(console, 'info').mockImplementation(() => {});
    try {
      const event = { type: 'PROBE_STEAM_START' as const, action: { kind: 'installDll' as const } };
      const next = aetherViewReducer(INITIAL_AETHER_VIEW_STATE, event);
      expect(infoSpy).not.toHaveBeenCalled();

      logAetherViewTransition(INITIAL_AETHER_VIEW_STATE, event, next);
      expect(infoSpy).toHaveBeenCalledTimes(1);
      expect(infoSpy).toHaveBeenCalledWith(
        '[sm=aether_view] event=PROBE_STEAM_START from=idle to=probingSteam action=installDll'
      );

      // Rejected transition logs once; idempotent FINISH from idle logs nothing.
      const rejectedEvent = { type: 'OPEN_UNINSTALL_CONFIRM' as const };
      const rejected = aetherViewReducer(next, rejectedEvent);
      logAetherViewTransition(next, rejectedEvent, rejected);
      expect(infoSpy).toHaveBeenCalledTimes(2);
      expect(infoSpy).toHaveBeenLastCalledWith(
        '[sm=aether_view] event=rejected_OPEN_UNINSTALL_CONFIRM phase=probingSteam'
      );

      logAetherViewTransition(INITIAL_AETHER_VIEW_STATE, { type: 'FINISH' }, INITIAL_AETHER_VIEW_STATE);
      expect(infoSpy).toHaveBeenCalledTimes(2);
    } finally {
      infoSpy.mockRestore();
    }
  });

  it('tracks external tool install/uninstall phase with lock and rejects overlapping actions', () => {
    const infoSpy = vi.spyOn(console, 'info').mockImplementation(() => {});
    try {
      const installing = aetherViewReducer(INITIAL_AETHER_VIEW_STATE, {
        type: 'START_EXTERNAL_TOOL',
        toolId: 'uco2',
        mode: 'install',
      });
      expect(installing).toEqual({
        phase: 'runningExternalTool',
        toolId: 'uco2',
        mode: 'install',
      });
      expect(isAetherViewLocked(installing)).toBe(true);
      expect(getActiveUpdate(installing)).toBeNull();

      logAetherViewTransition(
        INITIAL_AETHER_VIEW_STATE,
        { type: 'START_EXTERNAL_TOOL', toolId: 'uco2', mode: 'install' },
        installing
      );
      expect(infoSpy).toHaveBeenCalledWith(
        '[sm=aether_view] event=START_EXTERNAL_TOOL from=idle to=runningExternalTool tool=uco2 mode=install'
      );

      // Cannot start another external tool or desk update while locked.
      expect(
        aetherViewReducer(installing, {
          type: 'START_EXTERNAL_TOOL',
          toolId: 'ludusavi',
          mode: 'uninstall',
        })
      ).toBe(installing);
      expect(
        aetherViewReducer(installing, {
          type: 'START_DESK_UPDATE',
          kind: 'desk-update',
        })
      ).toBe(installing);

      const finished = aetherViewReducer(installing, { type: 'FINISH' });
      expect(finished).toEqual({ phase: 'idle' });
      expect(isAetherViewLocked(finished)).toBe(false);
    } finally {
      infoSpy.mockRestore();
    }
  });
});
