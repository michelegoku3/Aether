import { useCallback, useEffect, useRef, useState, memo } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { ResetSteamConfirmModal, UninstallDeskConfirmModal } from '../modals/UninstallDeskModal';
import { SteamCloseConfirmModal } from '../modals/SteamCloseConfirmModal';
import { getSettings } from '../hooks/useSettings';
import { useDeskUpdateProgress } from '../hooks/useDeskUpdateProgress';
import { useDllUpdateProgress } from '../hooks/useDllUpdateProgress';
import { useSteamDowngradeProgress } from '../hooks/useSteamDowngradeProgress';
import {
  EXTERNAL_TOOL_PROGRESS_EVENT,
  type ExternalToolId,
  type ExternalToolInstallProgress,
  type ExternalToolStatus,
} from '../types/externalTools';
import { ActiveUpdateKind, DllStatusInfo } from '../types/ui';
import type { SteamKillConsentArgs, SteamUpdateAdvisory } from '../types/steam';
import { toErrorMessage } from '../util/errors';
import { describeExternalToolProgress } from '../util/externalToolProgress';
import { logSm } from '../util/smLogger';
import { toast } from '../ui/toastStore';
import {
  INITIAL_AETHER_VIEW_STATE,
  aetherViewReducer,
  getActiveUpdate,
  isAetherViewLocked,
  logAetherViewTransition,
  type AetherViewEvent,
  type AetherViewState,
  type SteamGatedAction,
} from './aetherViewMachine';

interface AetherViewProps {
  isUpdateAvailable: boolean;
  isDeskUpdateAvailable: boolean;
  /** Installed AetherDesk version, resolved at app startup (passed down from
   * App.tsx) so the panel shows the correct value from its first render. */
  deskVersion: string;
  isDllUpdateTest: boolean;
  isDeskUpdateTest: boolean;
  steamUpdateAdvisory?: SteamUpdateAdvisory | null;
  onRefreshSteamAdvisory?: (forceRefresh?: boolean) => Promise<void>;
  onUpdateComplete: () => void;
  dllStatus: DllStatusInfo;
  onDllStatusChange: () => Promise<void>;
  /** Synchronously notified when any Aether panel lock starts or ends. */
  onUiLockChange?: (locked: boolean) => void;
  /** Synchronously notified while a desk/DLL/Steam update command is running. */
  onActiveUpdateChange?: (kind: ActiveUpdateKind | null) => void;
}

type StatusTone = 'info' | 'success' | 'error';

type AetherPageIndex = 0 | 1 | 2;

const AETHER_PAGES: readonly { index: AetherPageIndex; id: string; label: string }[] = [
  { index: 0, id: 'game-tools', label: 'Game Tools' },
  { index: 1, id: 'core', label: 'Core' },
  { index: 2, id: 'backup-cloud', label: 'Backup & Cloud' },
];

const EXTERNAL_TOOL_DISPLAY_NAMES: Record<ExternalToolId, string> = {
  steamless: 'Steamless',
  uco2: 'UCOnline2',
  ludusavi: 'Ludusavi',
  rclone: 'rclone',
};

const PAGE_TOOL_IDS: Record<0 | 2, readonly ExternalToolId[]> = {
  0: ['steamless', 'uco2'],
  2: ['ludusavi', 'rclone'],
};

const MODAL_PHASES = new Set<AetherViewState['phase']>([
  'resetPathConfirm',
  'uninstallConfirm',
  'uninstallResetSteam',
  'steamGate',
]);

/**
 * AETHER panel: AetherDesk and AetherDLL lifecycle (install/update/
 * uninstall), Steam update blocking and Steam path reset.
 *
 * Steam-side operations take no path from the UI: the backend commands
 * resolve it from settings (`commands::command_steam_path`), so only
 * orchestration remains here (docs/shared_contracts.md §8).
 */
export const AetherView = memo(function AetherView({
  isUpdateAvailable,
  isDeskUpdateAvailable,
  deskVersion,
  isDllUpdateTest,
  isDeskUpdateTest,
  steamUpdateAdvisory = null,
  onRefreshSteamAdvisory,
  onUpdateComplete,
  dllStatus,
  onDllStatusChange,
  onUiLockChange,
  onActiveUpdateChange,
}: AetherViewProps) {
  const [state, setState] = useState<AetherViewState>(INITIAL_AETHER_VIEW_STATE);
  const [testUpdatesEnabled, setTestUpdatesEnabled] = useState(false);
  const [pageIndex, setPageIndex] = useState<AetherPageIndex>(1);
  const [externalTools, setExternalTools] = useState<Partial<Record<ExternalToolId, ExternalToolStatus>>>({});
  const [toolProgress, setToolProgress] = useState<ExternalToolInstallProgress | null>(null);
  const toolsEpochRef = useRef(0);

  // Mirrors the state synchronously so rapid clicks within the same React tick
  // see the updated phase and parent lock callbacks fire immediately.
  const stateRef = useRef<AetherViewState>(state);
  stateRef.current = state;
  const onUiLockChangeRef = useRef(onUiLockChange);
  const onActiveUpdateChangeRef = useRef(onActiveUpdateChange);
  onUiLockChangeRef.current = onUiLockChange;
  onActiveUpdateChangeRef.current = onActiveUpdateChange;

  const transition = useCallback((event: AetherViewEvent): AetherViewState => {
    const prev = stateRef.current;
    const next = aetherViewReducer(prev, event);
    logAetherViewTransition(prev, event, next);
    if (next !== prev) {
      stateRef.current = next;
      const prevLocked = isAetherViewLocked(prev);
      const nextLocked = isAetherViewLocked(next);
      if (prevLocked !== nextLocked) {
        onUiLockChangeRef.current?.(nextLocked);
      }
      const prevUpdate = getActiveUpdate(prev);
      const nextUpdate = getActiveUpdate(next);
      if (prevUpdate !== nextUpdate) {
        onActiveUpdateChangeRef.current?.(nextUpdate);
      }
      setState(next);
    }
    return next;
  }, []);

  const isProcessing = isAetherViewLocked(state);
  const activeUpdate = getActiveUpdate(state);
  const isDeskUpdating = state.phase === 'runningDeskUpdate' && state.showProgress;
  const isDllUpdating = activeUpdate === 'dll-update';
  const steamSyncMode = state.phase === 'runningSteamSync' ? state.mode : null;
  const runningTool = state.phase === 'runningExternalTool' ? state : null;
  const deskUpdateProgress = useDeskUpdateProgress(isDeskUpdating);
  const dllUpdateProgress = useDllUpdateProgress(isDllUpdating);
  const steamDowngradeProgress = useSteamDowngradeProgress(steamSyncMode !== null);

  const goToPage = useCallback((nextIndex: AetherPageIndex) => {
    setPageIndex((prev) => {
      if (prev === nextIndex) return prev;
      logSm(
        'info',
        'aether_view',
        `event=PAGE_CHANGE from=${AETHER_PAGES[prev].id} to=${AETHER_PAGES[nextIndex].id}`,
        'ui-aether'
      );
      return nextIndex;
    });
  }, []);

  const stepPage = useCallback((delta: -1 | 1) => {
    setPageIndex((prev) => {
      const next = ((prev + delta + AETHER_PAGES.length) % AETHER_PAGES.length) as AetherPageIndex;
      logSm(
        'info',
        'aether_view',
        `event=PAGE_CHANGE from=${AETHER_PAGES[prev].id} to=${AETHER_PAGES[next].id}`,
        'ui-aether'
      );
      return next;
    });
  }, []);

  // Load external tool statuses once on mount; epoch guard ensures a stale
  // initial response never overwrites a newer install/uninstall result.
  useEffect(() => {
    let disposed = false;
    const fetchEpoch = toolsEpochRef.current;
    invoke<ExternalToolStatus[]>('get_all_external_tools_status')
      .then((list) => {
        if (disposed || !Array.isArray(list) || toolsEpochRef.current !== fetchEpoch) return;
        const map: Partial<Record<ExternalToolId, ExternalToolStatus>> = {};
        for (const item of list) {
          map[item.toolId] = item;
        }
        setExternalTools(map);
      })
      .catch(() => {
        // Non-fatal: cards remain usable with fallback labels if inspection fails.
      });
    return () => {
      disposed = true;
    };
  }, []);

  // Listen to inline install/update progress only while an external tool install is active.
  useEffect(() => {
    if (!runningTool || runningTool.mode !== 'install') {
      setToolProgress(null);
      return;
    }
    let disposed = false;
    let unlisten: (() => void) | null = null;
    const targetToolId = runningTool.toolId;

    void listen<ExternalToolInstallProgress>(EXTERNAL_TOOL_PROGRESS_EVENT, (event) => {
      if (!disposed && event.payload.toolId === targetToolId) {
        setToolProgress(event.payload);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, [runningTool?.toolId, runningTool?.mode]);

  // Keyboard navigation across pages when no modal or text input is active.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      if (MODAL_PHASES.has(stateRef.current.phase)) return;
      const target = event.target as HTMLElement | null;
      if (target && ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName)) return;
      if (event.key === 'ArrowLeft') {
        event.preventDefault();
        stepPage(-1);
      } else if (event.key === 'ArrowRight') {
        event.preventDefault();
        stepPage(1);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [stepPage]);

  const notifyBusy = useCallback(() => {
    toast.info('Wait for the current operation to finish.');
  }, []);

  // Safety net: never leave the app-wide lock stuck if AetherView unmounts.
  useEffect(() => {
    return () => {
      onActiveUpdateChangeRef.current?.(null);
      onUiLockChangeRef.current?.(false);
    };
  }, []);

  const showStatus = useCallback((text: string, type: StatusTone) => {
    toast.show(text, type, { replaceKey: 'aether-op' });
  }, []);

  const formatVersion = (value: string) => {
    if (!value || value === 'N/A') return 'N/A';
    if (value === '…') return '…'; // still resolving
    const normalized = value
      .toLowerCase()
      .replace(/^desk-/, '')
      .replace(/^dll-/, '')
      .replace(/^v/, '');
    return `v${normalized}`;
  };

  const refreshAfterDllChange = async () => {
    await onDllStatusChange();
    onUpdateComplete();
  };

  useEffect(() => {
    // "Restore" replaces "Uninstall" while test updates are enabled.
    getSettings()
      .then((settings) => setTestUpdatesEnabled(Boolean(settings.enable_test_updates)))
      .catch(() => {});
  }, [isUpdateAvailable, isDeskUpdateAvailable, isDeskUpdateTest]);

  const handleInstallDeskUpdate = async () => {
    if (isAetherViewLocked(stateRef.current)) {
      notifyBusy();
      return;
    }
    const next = transition({ type: 'START_DESK_UPDATE', kind: 'desk-update' });
    if (next.phase !== 'runningDeskUpdate') return;

    try {
      const result: string = await invoke('install_aether_desk_update');
      showStatus(result, 'success');
    } catch (err: unknown) {
      // Drop the live line before the status refresh: a stale "Downloading..."
      // would otherwise sit over the failure alert while the DLL check runs.
      transition({ type: 'HIDE_DESK_PROGRESS' });
      showStatus(`AetherDesk update failed: ${toErrorMessage(err)}`, 'error');
      await onDllStatusChange();
      onUpdateComplete();
    } finally {
      transition({ type: 'FINISH' });
    }
  };

  /**
   * Live line for the portable update: phase and elapsed seconds. The bar above
   * carries the progress. `null` until the first event, so the static
   * "Preparing..." text still covers the gap before the backend answers.
   */
  const deskUpdateLine = (() => {
    if (!isDeskUpdating) return null;
    // The first backend event can be a moment away, and the 6 s status alert
    // above expires: without this fallback the panel goes blank mid-update.
    if (!deskUpdateProgress) return 'Preparing AetherDesk portable update...';
    const { phase, elapsedSeconds } = deskUpdateProgress;
    const seconds = `${elapsedSeconds}s`;

    switch (phase) {
      case 'looking-up':
        return `Looking for a newer AetherDesk build (${seconds})`;
      case 'downloading':
        return `Downloading AetherDesk (${seconds})`;
      case 'extracting':
        return `Unpacking the update (${seconds})`;
      case 'staging':
        return `Preparing the restart (${seconds})`;
      case 'restarting':
        return 'Restarting AetherDesk to apply the update...';
    }
  })();

  const dllUpdateLine = (() => {
    if (!isDllUpdating) return null;
    if (!dllUpdateProgress) return 'Preparing AetherDLL install...';
    const { phase, elapsedSeconds } = dllUpdateProgress;
    const seconds = `${elapsedSeconds}s`;

    switch (phase) {
      case 'looking-up':
        return `Looking for the latest AetherDLL build (${seconds})`;
      case 'downloading':
        return `Downloading AetherDLL (${seconds})`;
      case 'verifying':
        return `Verifying AetherDLL package (${seconds})`;
      case 'installing':
        return `Installing AetherDLL into Steam (${seconds})`;
    }
  })();

  const steamDowngradeLine = (() => {
    if (!steamSyncMode) return null;
    const verb = steamSyncMode === 'update' ? 'Updating' : 'Downgrading';
    const noun = steamSyncMode === 'update' ? 'update' : 'downgrade';
    if (!steamDowngradeProgress) return `Preparing Steam client ${noun}...`;
    const { phase, completedPackages, totalPackages, targetBuild, elapsedSeconds } = steamDowngradeProgress;
    const seconds = `${elapsedSeconds}s`;

    switch (phase) {
      case 'fetching-manifest':
        return `Fetching Steam manifest for build ${targetBuild} (${seconds})`;
      case 'downloading':
        return `Downloading & verifying Steam packages ${completedPackages}/${totalPackages} (${seconds})`;
      case 'closing-steam':
        return `Closing Steam before applying ${noun} (${seconds})`;
      case 'applying':
        return `${verb} Steam to build ${targetBuild} (${seconds})`;
      case 'verifying':
        return `Verifying Steam build ${targetBuild} & locking updates (${seconds})`;
      case 'restarting':
        return 'Restarting Steam...';
    }
  })();

  /**
   * Schedules the external uninstaller helper and exits.
   * `deleteUserData` controls whether AetherData is deleted or kept in place.
   */
  const finishUninstall = async (deleteUserData: boolean) => {
    await invoke('uninstall_aether_desk', { deleteUserData });
  };

  /** Optional Reset Path, then real folder uninstall. */
  const cleanSteamThenUninstall = async (deleteUserData: boolean, allowSteamKill: boolean) => {
    try {
      // The backend commands resolve the Steam path from settings: only the
      // reset call remains here. It already deletes steam.cfg (one of the
      // Aether-created files), so updates are unblocked by that step alone.
      const args: SteamKillConsentArgs = { allowSteamKill };
      await invoke('reset_aether_steam_path', args);
      await refreshAfterDllChange().catch(() => {});
      await finishUninstall(deleteUserData);
    } catch (err: unknown) {
      showStatus(`Could not reset Steam and uninstall AetherDesk: ${toErrorMessage(err)}`, 'error');
    }
  };

  // ----- Uninstall flow ----------------------------------------------------
  // 1. Uninstall click → confirm modal (checkbox for user data)
  // 2. YES → probe Steam residuals
  //    - residuals > 0 → Reset-Steam-path confirm (the same popup as the
  //      Reset Path button, countdown included)
  //    - else → finishUninstall immediately
  // 3. Reset YES → Reset Path then finishUninstall
  //    Reset NO  → finishUninstall only
  // Cancel / Esc / overlay at any step aborts without touching disk.

  const handleUninstallDesk = () => {
    if (isAetherViewLocked(stateRef.current)) {
      notifyBusy();
      return;
    }
    transition({ type: 'OPEN_UNINSTALL_CONFIRM' });
  };

  // Test updates mode: the Uninstall button becomes Restore. Restore downloads
  // and reinstalls the latest stable AetherDesk build (the non-test version),
  // then restarts the app to apply it.
  const handleRestoreStable = async () => {
    if (isAetherViewLocked(stateRef.current)) {
      notifyBusy();
      return;
    }
    const next = transition({ type: 'START_DESK_UPDATE', kind: 'desk-restore' });
    if (next.phase !== 'runningDeskUpdate') return;

    try {
      const result: string = await invoke('restore_stable_desk');
      showStatus(result, 'success');
    } catch (err: unknown) {
      showStatus(`Restore failed: ${toErrorMessage(err)}`, 'error');
    } finally {
      transition({ type: 'FINISH' });
    }
  };

  const handleUninstallConfirm = async (deleteUserData: boolean) => {
    if (isAetherViewLocked(stateRef.current)) {
      notifyBusy();
      return;
    }
    const probing = transition({ type: 'UNINSTALL_PROBE_START' });
    if (probing.phase !== 'uninstallConfirm' || !probing.probing) return;

    try {
      // The probe is read-only and degrades to 0 when Steam is unconfigured
      // or unreachable: no need to read settings first to decide whether to
      // call it (one IPC + one DPAPI decryption saved).
      const residualCount = await invoke<number>('probe_aether_steam_residuals');

      if (residualCount > 0) {
        transition({ type: 'UNINSTALL_RESIDUALS_FOUND', deleteUserData });
        return;
      }

      transition({ type: 'UNINSTALL_START_FINISH' });
      await finishUninstall(deleteUserData);
    } catch (err: unknown) {
      showStatus(`AetherDesk uninstall failed: ${toErrorMessage(err)}`, 'error');
      transition({ type: 'FINISH' });
    }
  };

  const handleUninstallResetYes = async () => {
    const current = stateRef.current;
    if (current.phase !== 'uninstallResetSteam') return;
    await requestSteamGatedAction({ kind: 'uninstallDesk', deleteUserData: current.deleteUserData });
  };

  const handleUninstallResetNo = async () => {
    const current = stateRef.current;
    if (current.phase !== 'uninstallResetSteam') return;
    if (isAetherViewLocked(current)) {
      notifyBusy();
      return;
    }
    const { deleteUserData } = current;
    const next = transition({ type: 'UNINSTALL_START_FINISH' });
    if (next.phase !== 'runningAction') return;

    try {
      await finishUninstall(deleteUserData);
    } catch (err: unknown) {
      showStatus(`AetherDesk uninstall failed: ${toErrorMessage(err)}`, 'error');
      transition({ type: 'FINISH' });
    }
  };

  const cancelUninstall = () => {
    transition({ type: 'CANCEL_UNINSTALL' });
  };

  // ----- DLL / Steam actions -----------------------------------------------
  //
  // Every operation that writes into the Steam folder fails while Steam holds
  // its files. When Steam is open we ask first (SteamCloseConfirmModal); YES
  // re-runs the same action with `allowSteamKill`, so the backend terminates
  // Steam and performs the write in one command. NO normally only closes the
  // popup; on the AetherDesk uninstall path it skips the optional Steam clean
  // and keeps uninstalling, mirroring "No, just uninstall".

  const installDll = async (allowSteamKill: boolean) => {
    const args: SteamKillConsentArgs = { allowSteamKill };
    try {
      const result = await invoke<string>('install_aether_dll', args);
      showStatus(result, 'success');
      await refreshAfterDllChange();
    } catch (err: unknown) {
      showStatus(`AetherDLL installation failed: ${toErrorMessage(err)}`, 'error');
    }
  };

  const uninstallDll = async (allowSteamKill: boolean) => {
    const args: SteamKillConsentArgs = { allowSteamKill };
    try {
      const result = await invoke<string>('uninstall_aether_dll', args);
      showStatus(result, 'success');
      await refreshAfterDllChange();
    } catch (err: unknown) {
      showStatus(`AetherDLL uninstall failed: ${toErrorMessage(err)}`, 'error');
    }
  };

  const resetSteamPath = async (allowSteamKill: boolean) => {
    const args: SteamKillConsentArgs = { allowSteamKill };
    try {
      // `reset_aether_steam_path` removes every Aether-created file, steam.cfg
      // included: no second IPC has to unblock Steam updates.
      const msg = await invoke<string>('reset_aether_steam_path', args);
      await refreshAfterDllChange();
      showStatus(msg, 'success');
    } catch (err: unknown) {
      showStatus(`Steam path reset failed: ${toErrorMessage(err)}`, 'error');
    }
  };

  const setSteamUpdateBlock = async (blocked: boolean, allowSteamKill: boolean) => {
    const args: SteamKillConsentArgs = { allowSteamKill };
    try {
      const msg = await invoke<string>(blocked ? 'block_steam_updates' : 'unblock_steam_updates', args);
      showStatus(msg, 'success');
    } catch (err: unknown) {
      showStatus(`Could not update Steam update block: ${toErrorMessage(err)}`, 'error');
    } finally {
      // The label is derived from the persisted state: refresh even after a
      // failure, because the gate may already have closed Steam. The read is
      // advisory, so a failure here must not turn a successful write into a
      // rejected promise.
      await onDllStatusChange().catch(() => {});
      await onRefreshSteamAdvisory?.(false).catch(() => {});
    }
  };

  const syncSteamClient = async (mode: 'update' | 'downgrade', allowSteamKill: boolean) => {
    const args: SteamKillConsentArgs = { allowSteamKill };
    try {
      const msg = await invoke<string>('downgrade_steam_client', args);
      showStatus(msg, 'success');
    } catch (err: unknown) {
      const label = mode === 'update' ? 'Steam update' : 'Steam downgrade';
      showStatus(`${label} failed: ${toErrorMessage(err)}`, 'error');
    } finally {
      await onDllStatusChange().catch(() => {});
      await onRefreshSteamAdvisory?.(true).catch(() => {});
    }
  };

  const runSteamGatedAction = async (action: SteamGatedAction, allowSteamKill: boolean) => {
    transition({ type: 'RUN_STEAM_ACTION' });
    switch (action.kind) {
      case 'installDll':
        return installDll(allowSteamKill);
      case 'uninstallDll':
        return uninstallDll(allowSteamKill);
      case 'resetPath':
        return resetSteamPath(allowSteamKill);
      case 'blockSteamUpdates':
        return setSteamUpdateBlock(true, allowSteamKill);
      case 'unblockSteamUpdates':
        return setSteamUpdateBlock(false, allowSteamKill);
      case 'syncSteam':
        return syncSteamClient(action.mode, allowSteamKill);
      case 'uninstallDesk':
        return cleanSteamThenUninstall(action.deleteUserData, allowSteamKill);
    }
  };

  const requestSteamGatedAction = async (action: SteamGatedAction) => {
    if (isAetherViewLocked(stateRef.current)) {
      notifyBusy();
      return;
    }
    const probing = transition({ type: 'PROBE_STEAM_START', action });
    if (probing.phase !== 'probingSteam') return;

    let steamRunning = false;
    try {
      // Fresh scan: the cached monitor can be a second stale, and the popup has
      // to appear exactly when the command would otherwise refuse.
      steamRunning = await invoke<boolean>('probe_steam_running');
    } catch {
      // Advisory probe: without an answer the command's own guard still decides.
    }
    if (steamRunning) {
      // Stay locked while the user decides; YES/NO/X release the guard.
      transition({ type: 'STEAM_GATE_OPEN' });
      return;
    }
    try {
      await runSteamGatedAction(action, false);
    } finally {
      transition({ type: 'FINISH' });
    }
  };

  const handleSteamGateConfirm = async () => {
    const current = stateRef.current;
    if (current.phase !== 'steamGate') return;
    const action = current.action;
    try {
      await runSteamGatedAction(action, true);
    } finally {
      transition({ type: 'FINISH' });
    }
  };

  /** X / Escape / overlay: dismiss and abort, nothing runs. */
  const handleSteamGateCancel = () => {
    transition({ type: 'CANCEL_STEAM_GATE' });
  };

  /** NO on the uninstall path: skip the Steam clean, still remove AetherDesk. */
  const handleSteamGateSkipClean = async () => {
    const current = stateRef.current;
    if (current.phase !== 'steamGate' || current.action.kind !== 'uninstallDesk') return;
    const { deleteUserData } = current.action;
    transition({ type: 'UNINSTALL_START_FINISH' });
    try {
      await finishUninstall(deleteUserData);
    } catch (err: unknown) {
      showStatus(`AetherDesk uninstall failed: ${toErrorMessage(err)}`, 'error');
    } finally {
      transition({ type: 'FINISH' });
    }
  };

  const handleToggleSteamBlock = () => {
    // Both directions write into the Steam folder, so they go through the same
    // gate as install/uninstall: Steam is closed (with consent) before the file
    // is touched, and the panel stays locked while the user decides.
    return requestSteamGatedAction({
      kind: dllStatus.isSteamBlocked ? 'unblockSteamUpdates' : 'blockSteamUpdates',
    });
  };

  const handleResetPath = async () => {
    await requestSteamGatedAction({ kind: 'resetPath' });
  };

  const handleInstallExternalTool = async (toolId: ExternalToolId) => {
    if (isAetherViewLocked(stateRef.current)) {
      notifyBusy();
      return;
    }
    const current = externalTools[toolId];
    const displayName = current?.displayName ?? EXTERNAL_TOOL_DISPLAY_NAMES[toolId];
    const verb =
      current?.state === 'outdated' ? 'updated' : current?.state === 'corrupted' ? 'reinstalled' : 'installed';

    const next = transition({ type: 'START_EXTERNAL_TOOL', toolId, mode: 'install' });
    if (next.phase !== 'runningExternalTool') return;
    setToolProgress(null);

    try {
      const updated = await invoke<ExternalToolStatus>('install_external_tool', { toolId });
      toolsEpochRef.current += 1;
      setExternalTools((prev) => ({ ...prev, [toolId]: updated }));
      logSm(
        'info',
        'aether_view',
        `event=EXTERNAL_TOOL_INSTALL_OK tool=${toolId} state=${updated.state} version=${updated.installedVersion ?? 'none'}`,
        'ui-aether'
      );
      showStatus(`${updated.displayName} (${updated.requiredVersion}) ${verb} successfully.`, 'success');
      onUpdateComplete();
    } catch (err: unknown) {
      const message = toErrorMessage(err);
      logSm('warn', 'aether_view', `event=EXTERNAL_TOOL_INSTALL_ERR tool=${toolId} err=${message}`, 'ui-aether');
      showStatus(`${displayName} install failed: ${message}`, 'error');
    } finally {
      setToolProgress(null);
      transition({ type: 'FINISH' });
    }
  };

  const handleUninstallExternalTool = async (toolId: ExternalToolId) => {
    if (isAetherViewLocked(stateRef.current)) {
      notifyBusy();
      return;
    }
    const current = externalTools[toolId];
    const displayName = current?.displayName ?? EXTERNAL_TOOL_DISPLAY_NAMES[toolId];
    if (!current || current.state === 'missing') {
      toast.info(`${displayName} is not installed.`);
      return;
    }

    const next = transition({ type: 'START_EXTERNAL_TOOL', toolId, mode: 'uninstall' });
    if (next.phase !== 'runningExternalTool') return;

    try {
      const updated = await invoke<ExternalToolStatus>('uninstall_external_tool', { toolId });
      toolsEpochRef.current += 1;
      setExternalTools((prev) => ({ ...prev, [toolId]: updated }));
      logSm(
        'info',
        'aether_view',
        `event=EXTERNAL_TOOL_UNINSTALL_OK tool=${toolId} state=${updated.state}`,
        'ui-aether'
      );
      if (updated.state === 'missing') {
        showStatus(`${updated.displayName} uninstalled.`, 'success');
      } else {
        showStatus(`${updated.displayName} removed (custom user files were preserved).`, 'info');
      }
      onUpdateComplete();
    } catch (err: unknown) {
      const message = toErrorMessage(err);
      logSm('warn', 'aether_view', `event=EXTERNAL_TOOL_UNINSTALL_ERR tool=${toolId} err=${message}`, 'ui-aether');
      showStatus(`${displayName} uninstall failed: ${message}`, 'error');
    } finally {
      transition({ type: 'FINISH' });
    }
  };

  const formatSteamBuild = (advisory: SteamUpdateAdvisory | null) => {
    if (advisory === null) return '…';
    if (advisory.localBuild == null) return 'N/A';
    if (advisory.channel === 'stable') return `s${advisory.localBuild}`;
    if (advisory.channel === 'beta') return `b${advisory.localBuild}`;
    return 'N/A';
  };

  const showSteamDowngrade = Boolean(steamUpdateAdvisory?.downgradeAvailable);
  const showSteamUpdate = !showSteamDowngrade && Boolean(steamUpdateAdvisory?.updateAvailable);
  const steamUpdateTooltip = steamUpdateAdvisory?.approvedBuild
    ? `Update Steam to the approved Stable build (s${steamUpdateAdvisory.approvedBuild}) and lock updates automatically.`
    : 'Update Steam to the approved Stable build and lock updates automatically.';
  const steamDowngradeTooltip = steamUpdateAdvisory?.downgradeTargetBuild
    ? `Downgrade Steam to the approved Stable build (s${steamUpdateAdvisory.downgradeTargetBuild}) and lock updates automatically.`
    : 'Downgrade Steam to the approved Stable build and lock updates automatically.';

  const pageHasUpdate: Record<AetherPageIndex, boolean> = {
    0: PAGE_TOOL_IDS[0].some((id) => externalTools[id]?.state === 'outdated'),
    1: isDeskUpdateAvailable || (dllStatus.isInstalled && isUpdateAvailable) || showSteamUpdate || showSteamDowngrade,
    2: PAGE_TOOL_IDS[2].some((id) => externalTools[id]?.state === 'outdated'),
  };

  const prevPageIndex = ((pageIndex + AETHER_PAGES.length - 1) % AETHER_PAGES.length) as AetherPageIndex;
  const nextPageIndex = ((pageIndex + 1) % AETHER_PAGES.length) as AetherPageIndex;
  const prevArrowHasUpdate = pageHasUpdate[prevPageIndex];
  const nextArrowHasUpdate = pageHasUpdate[nextPageIndex];

  const externalToolProgressInfo = (() => {
    if (!runningTool) return null;
    const displayName =
      externalTools[runningTool.toolId]?.displayName ?? EXTERNAL_TOOL_DISPLAY_NAMES[runningTool.toolId];
    if (runningTool.mode === 'uninstall') {
      return {
        label: `Uninstalling ${displayName}...`,
        percent: undefined as number | undefined,
        displayName,
      };
    }
    const info = describeExternalToolProgress(toolProgress);
    return {
      label: `${displayName}: ${info.label}`,
      percent: info.percent,
      displayName,
    };
  })();

  const formatExternalToolMeta = (status: ExternalToolStatus | undefined) => {
    if (!status) return '…';
    if (status.state === 'missing') return 'N/A';
    if (status.state === 'corrupted') return 'Corrupted';
    if (status.state === 'outdated') {
      return status.installedVersion
        ? `${status.installedVersion} → ${status.requiredVersion}`
        : `→ ${status.requiredVersion}`;
    }
    return status.installedVersion ?? status.requiredVersion;
  };

  const renderExternalToolPanel = (toolId: ExternalToolId) => {
    const status = externalTools[toolId];
    const displayName = status?.displayName ?? EXTERNAL_TOOL_DISPLAY_NAMES[toolId];
    const toolState = status?.state ?? 'missing';
    const isBusyWithThis = runningTool?.toolId === toolId;
    const primaryLabel =
      toolState === 'ready'
        ? 'Installed'
        : toolState === 'outdated'
          ? 'Update'
          : toolState === 'corrupted'
            ? 'Reinstall'
            : 'Install';
    const primaryDisabled = !status || toolState === 'ready' || isBusyWithThis;
    const uninstallDisabled = !status || toolState === 'missing' || isBusyWithThis;

    return (
      <div className="aether-panel" key={toolId}>
        <div className="panel-header">
          <span className="panel-title">{displayName}</span>
          <span className="panel-meta">{formatExternalToolMeta(status)}</span>
        </div>
        <div className="panel-actions">
          <button
            onClick={() => void handleInstallExternalTool(toolId)}
            className="panel-btn"
            disabled={primaryDisabled}
            title={
              toolState === 'outdated' && status ? `Update ${displayName} to ${status.requiredVersion}` : undefined
            }
          >
            {primaryLabel}
            {toolState === 'outdated' && (
              <span
                className="btn-update-dot"
                title={`${displayName} ${status?.requiredVersion ?? ''} update is ready!`}
              ></span>
            )}
          </button>

          <button
            onClick={() => void handleUninstallExternalTool(toolId)}
            className="panel-btn"
            disabled={uninstallDisabled}
          >
            Uninstall
          </button>
        </div>
      </div>
    );
  };

  const activeProgress = (() => {
    if (deskUpdateLine) {
      return {
        labelId: 'aether-desk-update-label',
        ariaLabel: 'AetherDesk update',
        label: deskUpdateLine,
        valueNow: deskUpdateProgress ? deskUpdateProgress.progress : undefined,
        fillWidth: `${deskUpdateProgress?.progress ?? 0}%`,
      };
    }
    if (dllUpdateLine) {
      return {
        labelId: 'aether-dll-update-label',
        ariaLabel: 'AetherDLL install',
        label: dllUpdateLine,
        valueNow: dllUpdateProgress ? dllUpdateProgress.progress : undefined,
        fillWidth: `${dllUpdateProgress?.progress ?? 0}%`,
      };
    }
    if (steamDowngradeLine) {
      return {
        labelId: 'steam-downgrade-label',
        ariaLabel: 'Steam client downgrade',
        label: steamDowngradeLine,
        valueNow: steamDowngradeProgress ? steamDowngradeProgress.progress : undefined,
        fillWidth: `${steamDowngradeProgress?.progress ?? 0}%`,
      };
    }
    if (externalToolProgressInfo) {
      return {
        labelId: 'external-tool-progress-label',
        ariaLabel: `${externalToolProgressInfo.displayName} progress`,
        label: externalToolProgressInfo.label,
        valueNow: externalToolProgressInfo.percent,
        fillWidth: `${externalToolProgressInfo.percent ?? 100}%`,
      };
    }
    return null;
  })();

  return (
    <div className="aether-view">
      <h1 className="aether-title">AETHER</h1>

      <div className="aether-progress-slot">
        {activeProgress && (
          <div className="version-progress aether-update-progress">
            <div className="version-progress-label" id={activeProgress.labelId}>
              {activeProgress.label}
            </div>
            <div
              className="version-progress-bar"
              role="progressbar"
              aria-label={activeProgress.ariaLabel}
              aria-describedby={activeProgress.labelId}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={activeProgress.valueNow}
            >
              <div className="version-progress-fill" style={{ width: activeProgress.fillWidth }} />
            </div>
          </div>
        )}
      </div>

      <div className="aether-carousel">
        <button
          type="button"
          className="aether-carousel-arrow"
          aria-label="Previous page"
          title={AETHER_PAGES[prevPageIndex].label}
          onClick={() => stepPage(-1)}
        >
          <span aria-hidden="true">‹</span>
          {prevArrowHasUpdate && (
            <span className="btn-update-dot" title={`Updates available in ${AETHER_PAGES[prevPageIndex].label}`}></span>
          )}
        </button>

        <div className="aether-carousel-track" role="tabpanel" aria-label={AETHER_PAGES[pageIndex].label}>
          {pageIndex === 1 ? (
            <>
              {/* SECTION 1: AetherDesk */}
              <div className="aether-panel">
                <div className="panel-header">
                  <span className="panel-title">AetherDesk</span>
                  <span className="panel-meta">{formatVersion(deskVersion)}</span>
                </div>
                <div className="panel-actions">
                  <button
                    onClick={handleInstallDeskUpdate}
                    className="panel-btn"
                    disabled={!isDeskUpdateAvailable || activeUpdate === 'desk-update'}
                  >
                    {isDeskUpdateAvailable ? 'Update' : 'Updated'}
                    {isDeskUpdateAvailable && (
                      <span
                        className={`btn-update-dot${isDeskUpdateTest ? ' test' : ''}`}
                        title={isDeskUpdateTest ? 'AetherDesk TEST update is ready!' : 'AetherDesk update is ready!'}
                      ></span>
                    )}
                  </button>

                  <button
                    onClick={testUpdatesEnabled ? handleRestoreStable : handleUninstallDesk}
                    className="panel-btn"
                    disabled={testUpdatesEnabled && activeUpdate === 'desk-restore'}
                    title={testUpdatesEnabled ? 'Restore the stable build (leave test channel)' : undefined}
                  >
                    {testUpdatesEnabled ? 'Restore' : 'Uninstall'}
                  </button>
                </div>
              </div>

              {/* SECTION 2: AetherDLL */}
              <div className="aether-panel">
                <div className="panel-header">
                  <span className="panel-title">AetherDLL</span>
                  <span className="panel-meta">
                    {dllStatus.isInstalled ? formatVersion(dllStatus.installedVersion) : 'N/A'}
                  </span>
                </div>
                <div className="panel-actions">
                  <button
                    onClick={() => void requestSteamGatedAction({ kind: 'installDll' })}
                    className="panel-btn"
                    disabled={(dllStatus.isInstalled && !isUpdateAvailable) || activeUpdate === 'dll-update'}
                  >
                    {dllStatus.isInstalled && isUpdateAvailable
                      ? 'Update'
                      : dllStatus.isInstalled
                        ? 'Updated'
                        : 'Install'}
                    {dllStatus.isInstalled && isUpdateAvailable && (
                      <span
                        className={`btn-update-dot${isDllUpdateTest ? ' test' : ''}`}
                        title={isDllUpdateTest ? 'AetherDLL TEST update is ready!' : 'AetherDLL update is ready!'}
                      ></span>
                    )}
                  </button>

                  <button
                    onClick={() => {
                      if (!dllStatus.isInstalled) {
                        toast.info('AetherDLL is not installed.');
                        return;
                      }
                      void requestSteamGatedAction({ kind: 'uninstallDll' });
                    }}
                    className="panel-btn"
                  >
                    Uninstall
                  </button>
                </div>
              </div>

              {/* SECTION 3: Steam */}
              <div className="aether-panel">
                <div className="panel-header">
                  <span className="panel-title">Steam</span>
                  <span className="panel-meta">{formatSteamBuild(steamUpdateAdvisory)}</span>
                </div>
                <div className="panel-actions">
                  {showSteamDowngrade ? (
                    <button
                      onClick={() => void requestSteamGatedAction({ kind: 'syncSteam', mode: 'downgrade' })}
                      className="panel-btn"
                      disabled={activeUpdate === 'steam-downgrade'}
                      title={steamDowngradeTooltip}
                    >
                      Downgrade
                      <span className="btn-update-dot steam-downgrade" title={steamDowngradeTooltip}></span>
                    </button>
                  ) : showSteamUpdate ? (
                    <button
                      onClick={() => void requestSteamGatedAction({ kind: 'syncSteam', mode: 'update' })}
                      className="panel-btn"
                      disabled={activeUpdate === 'steam-update'}
                      title={steamUpdateTooltip}
                    >
                      Update
                      <span className="btn-update-dot steam-safe" title={steamUpdateTooltip}></span>
                    </button>
                  ) : (
                    <button onClick={() => void handleToggleSteamBlock()} className="panel-btn">
                      {dllStatus.isSteamBlocked ? 'Unlock Update' : 'Block Update'}
                    </button>
                  )}

                  <button
                    onClick={() => {
                      if (isAetherViewLocked(stateRef.current)) {
                        notifyBusy();
                        return;
                      }
                      transition({ type: 'OPEN_RESET_CONFIRM' });
                    }}
                    className="panel-btn"
                  >
                    Reset Path
                  </button>
                </div>
              </div>
            </>
          ) : (
            PAGE_TOOL_IDS[pageIndex].map((toolId) => renderExternalToolPanel(toolId))
          )}
        </div>

        <button
          type="button"
          className="aether-carousel-arrow"
          aria-label="Next page"
          title={AETHER_PAGES[nextPageIndex].label}
          onClick={() => stepPage(1)}
        >
          <span aria-hidden="true">›</span>
          {nextArrowHasUpdate && (
            <span className="btn-update-dot" title={`Updates available in ${AETHER_PAGES[nextPageIndex].label}`}></span>
          )}
        </button>
      </div>

      <div className="aether-carousel-dots" role="tablist" aria-label="Aether sections">
        {AETHER_PAGES.map((page) => {
          const active = page.index === pageIndex;
          const hasUpdate = !active && pageHasUpdate[page.index];
          return (
            <button
              key={page.id}
              type="button"
              role="tab"
              aria-selected={active}
              aria-label={page.label}
              title={page.label}
              className={`aether-carousel-dot${active ? ' active' : ''}${hasUpdate ? ' has-update' : ''}`}
              onClick={() => goToPage(page.index)}
            />
          );
        })}
      </div>

      {state.phase === 'resetPathConfirm' && (
        <ResetSteamConfirmModal
          isProcessing={isProcessing}
          onConfirm={() => void handleResetPath()}
          onCancel={() => transition({ type: 'CANCEL_RESET_CONFIRM' })}
        />
      )}

      {state.phase === 'uninstallConfirm' && (
        <UninstallDeskConfirmModal
          isProcessing={isProcessing}
          onConfirm={handleUninstallConfirm}
          onCancel={cancelUninstall}
        />
      )}

      {state.phase === 'uninstallResetSteam' && (
        <ResetSteamConfirmModal
          isProcessing={isProcessing}
          onConfirm={handleUninstallResetYes}
          onReject={handleUninstallResetNo}
          onCancel={cancelUninstall}
        />
      )}

      {state.phase === 'steamGate' && (
        <SteamCloseConfirmModal
          onConfirm={() => void handleSteamGateConfirm()}
          onCancel={handleSteamGateCancel}
          onReject={state.action.kind === 'uninstallDesk' ? () => void handleSteamGateSkipClean() : undefined}
        />
      )}
    </div>
  );
});
