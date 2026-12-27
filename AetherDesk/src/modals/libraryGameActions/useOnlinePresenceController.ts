import { useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { OnlineStatus } from '../OnlinePanel';
import type { AppPresenceMode } from '../OnlineChoiceModal';
import { resolveEffectivePresenceMode } from '../onlineChoiceState';
import type { ExternalToolStatus } from '../../types/externalTools';
import type { OnlineActionResult, PresenceToggleArgs } from '../../types/online';
import { toErrorMessage } from '../../util/errors';
import { checkGameRunning } from '../../util/gameGuard';
import { toast } from '../../ui/toastStore';

interface OnlinePresenceSnapshot {
  aetherOnline: boolean;
  uco2Online: boolean;
  ofmePresent: boolean;
  uco2FilesPresent: boolean;
  showOnline: boolean;
  aetherExcluded: boolean;
  presenceDefaultShowOnline: boolean;
}

const INITIAL_PRESENCE: OnlinePresenceSnapshot = {
  aetherOnline: false,
  uco2Online: false,
  ofmePresent: false,
  uco2FilesPresent: false,
  showOnline: false,
  aetherExcluded: false,
  presenceDefaultShowOnline: true,
};

interface UseOnlinePresenceControllerParams {
  appId: string;
  gameName: string;
  liveInstalled: boolean;
  mountedRef: { current: boolean };
  onStatus: (message: string, type: 'info' | 'success' | 'error') => void;
}

export function useOnlinePresenceController({
  appId,
  gameName,
  liveInstalled,
  mountedRef,
  onStatus,
}: UseOnlinePresenceControllerParams) {
  const [showOnlineChoice, setShowOnlineChoice] = useState(false);
  const [showOnlinePanel, setShowOnlinePanel] = useState(false);
  const [onlineBusy, setOnlineBusy] = useState(false);
  const [presence, setPresence] = useState<OnlinePresenceSnapshot>(INITIAL_PRESENCE);
  // OFME "Clean" (removes the online-fix.me files AND the UCOnline2 files).
  const [cleanConfirm, setCleanConfirm] = useState<string | null>(null);
  const [cleanWarning, setCleanWarning] = useState<string | null>(null);
  const [cleanBusy, setCleanBusy] = useState(false);
  const [uco2InstallStatus, setUco2InstallStatus] = useState<ExternalToolStatus | null>(null);

  const onlineOpenBusyRef = useRef(false);
  const onlineStateSeqRef = useRef(0);

  // Read-only: the ONLINE popup reports the presence settings the game already
  // has. Opening it must never change them — an on-disk spoof already displays
  // as None through `currentPresenceMode`, while a change happens only when the
  // user picks a mode.
  const refreshOnlineStates = async () => {
    const seq = ++onlineStateSeqRef.current;
    try {
      // Parallel checks. UCO2 is read from get_online_status — the state record
      // written by the panel (Engine::status: record present + ini/dll
      // actually on disk). NOT is_uco2_active: that probe reads union-crax.ini,
      // a RUNTIME file UCO2 leaves on disk even after Disable → a false
      // "always active" that blocked Online Aether.
      // 'broken' (record without files) counts as inactive for the gate.
      const [aetherOnRaw, uco2Status, showOnRaw, excludedOnRaw, defaultShowOnline, foreign] = await Promise.all([
        invoke<boolean>('get_aetheronline', { appId: Number(appId) }),
        invoke<OnlineStatus>('get_online_status', { appId: Number(appId) }),
        invoke<boolean>('get_aether_showonline', { appId: Number(appId) }),
        invoke<boolean>('get_aether_excluded', { appId: Number(appId) }),
        invoke<boolean>('get_presence_default_mode'),
        invoke<{ ofme: boolean; uco2: boolean }>('inspect_foreign_online', { appId: Number(appId) }),
      ]);
      if (!mountedRef.current || seq !== onlineStateSeqRef.current) {
        return;
      }
      const uco2Files = Boolean(foreign?.uco2);
      setPresence({
        aetherOnline: Boolean(aetherOnRaw),
        uco2Online: uco2Status?.state === 'enabled' || uco2Files,
        ofmePresent: Boolean(foreign?.ofme),
        uco2FilesPresent: uco2Files,
        showOnline: Boolean(showOnRaw),
        aetherExcluded: Boolean(excludedOnRaw),
        presenceDefaultShowOnline: defaultShowOnline !== false,
      });
    } catch {
      // Keep the previous state on failure.
    }
  };

  const handleOpenOnline = async () => {
    if (onlineOpenBusyRef.current) {
      return;
    }
    if (!liveInstalled) {
      toast.error('Online requires the game to be installed in Steam first.');
      return;
    }
    onlineOpenBusyRef.current = true;
    try {
      if (await checkGameRunning(appId, gameName)) {
        return;
      }
      await refreshOnlineStates();
      if (mountedRef.current) {
        setShowOnlineChoice(true);
      }
    } finally {
      onlineOpenBusyRef.current = false;
    }
  };

  const currentPresenceMode: AppPresenceMode = resolveEffectivePresenceMode(
    presence.aetherOnline,
    presence.showOnline,
    presence.aetherExcluded,
    presence.presenceDefaultShowOnline,
    presence.ofmePresent || presence.uco2Online || presence.uco2FilesPresent
  );

  const handleSelectPresenceMode = async (next: AppPresenceMode) => {
    if (next === currentPresenceMode) return;
    setOnlineBusy(true);
    try {
      const command =
        next === 'aetheronline'
          ? 'set_aetheronline'
          : next === 'showonline'
            ? 'set_aether_showonline'
            : 'set_aether_excluded';
      // A single argument contract for the three commands: the shape stays
      // typed even though the command name is picked at runtime, so a Rust-side
      // rename breaks compilation instead of behavior.
      const args: PresenceToggleArgs = { appId: Number(appId), enabled: true };
      const result: string = await invoke<string>(command, args);
      onStatus(result, 'success');
      await refreshOnlineStates();
    } catch (err: unknown) {
      onStatus(`Failed to set online mode: ${toErrorMessage(err)}`, 'error');
    } finally {
      setOnlineBusy(false);
    }
  };

  const openUco2PanelDirect = async () => {
    // UCO2 requires None: Show Online on wire 480 breaks invites.
    if (currentPresenceMode !== 'none') {
      setOnlineBusy(true);
      try {
        await invoke<string>('set_aether_excluded', {
          appId: Number(appId),
          enabled: true,
        } satisfies PresenceToggleArgs);
        await refreshOnlineStates();
      } catch (err: unknown) {
        onStatus(`Failed to switch to None for UCO2: ${toErrorMessage(err)}`, 'error');
        setOnlineBusy(false);
        return;
      }
      setOnlineBusy(false);
    }
    setShowOnlineChoice(false);
    setShowOnlinePanel(true);
  };

  const handleOpenUco2Panel = async () => {
    // When UCO2 is not yet active on this game, enforce tool install/update
    // before mutating presence mode or opening the panel. Games that already
    // have UCO2 active can still open the panel so Disable works offline.
    if (!presence.uco2Online && !presence.uco2FilesPresent) {
      try {
        const toolStatus = await invoke<ExternalToolStatus>('get_external_tool_status', {
          toolId: 'uco2',
        });
        if (toolStatus.state !== 'ready') {
          setUco2InstallStatus(toolStatus);
          return;
        }
      } catch (err: unknown) {
        onStatus(`Failed to check UCO2 status: ${toErrorMessage(err)}`, 'error');
        return;
      }
    }
    await openUco2PanelDirect();
  };

  // Closing the UCO2 panel does NOT close the chain: we return to the online
  // choice popup (with reloaded states, so the UCO2 ACTIVE badge is fresh),
  // not to the Modify popup and least of all to the library.
  const handleCloseUco2Panel = async () => {
    setShowOnlinePanel(false);
    await refreshOnlineStates();
    setShowOnlineChoice(true);
  };

  // "Clean" in the OFME banner: one action removes the online-fix.me files and
  // the UCOnline2 files (an OFME drop overwrites UCO2). The backend owns the
  // confirmation text; the first call only asks, the second one (confirm) acts.
  const runClean = async (confirm: boolean) => {
    setCleanBusy(true);
    if (confirm) setCleanConfirm(null);
    try {
      const result = await invoke<OnlineActionResult>('clean_online_conflicts', {
        appId: Number(appId),
        confirm,
      });
      if (result.confirmationRequired) {
        setCleanConfirm(result.message);
        return;
      }
      if (result.warning) setCleanWarning(result.warning);
      onStatus(result.message, result.success ? 'success' : 'error');
      await refreshOnlineStates();
    } catch (err: unknown) {
      onStatus(`Clean failed: ${toErrorMessage(err)}`, 'error');
    } finally {
      setCleanBusy(false);
    }
  };

  return {
    showOnlineChoice,
    setShowOnlineChoice,
    showOnlinePanel,
    onlineBusy,
    uco2Online: presence.uco2Online,
    ofmePresent: presence.ofmePresent,
    uco2FilesPresent: presence.uco2FilesPresent,
    cleanConfirm,
    setCleanConfirm,
    cleanWarning,
    setCleanWarning,
    cleanBusy,
    uco2InstallStatus,
    setUco2InstallStatus,
    currentPresenceMode,
    handleOpenOnline,
    handleSelectPresenceMode,
    handleOpenUco2Panel,
    handleCloseUco2Panel,
    runClean,
  };
}
