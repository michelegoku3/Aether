import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { GameHeroImage } from '../ui/GameHeroImage';
import { DownloadIcon, TrophyIcon, WrenchIcon } from '../ui/icons';
import { useLibraryGames, type LuaManifestIssue } from '../hooks/useLibraryGames';
import { useModalDismiss } from '../hooks/useModalDismiss';
import { AchievementsModal } from './AchievementsModal';
import { OnlinePanel, type OnlineStatus } from './OnlinePanel';
import { OnlineChoiceModal, type AppPresenceMode } from './OnlineChoiceModal';
import { CleanupModal } from './CleanupModal';
import { CloudConflictModal } from './CloudConflictModal';
import { ExternalToolInstallModal } from './ExternalToolInstallModal';
import { SteamCloseConfirmModal } from './SteamCloseConfirmModal';
import { useCloudSaves } from '../hooks/useCloudSaves';
import { resolveEffectivePresenceMode } from './onlineChoiceState';
import type { ExternalToolStatus } from '../types/externalTools';
import type { OnlineActionResult, PresenceToggleArgs } from '../types/online';
import { toErrorMessage } from '../util/errors';
import { resolveLiveGame } from '../util/library';

export interface LibraryActionGame {
  id: number;
  name: string;
  appId: string;
  installDir: string;
  libraryPath: string;
  gamePath: string;
  installed: boolean;
  /** Steam is still writing this game's content (`StateFlags`). */
  installing: boolean;
  imageUrl?: string;
  heroImageUrl?: string;
  /** Malformed pins of this game's Lua, as reported by the Library scan. */
  luaIssues?: LuaManifestIssue[];
}

/** Report returned by the backend `sync_hubcap_game_manifest` command. */
interface GameManifestSyncReport {
  appId: number;
  pins: number;
  missing: number;
  generated: number;
  installed: number;
  restored?: number;
  skipped: boolean;
  /**
   * `InstalledDepots` entries restored to the manifest actually on disk.
   * Steam computes its download/update delta from that GID, so a stale one
   * blocks every download with a generic connection error even when all
   * pinned manifests are local.
   */
  acfRepaired: number;
  /** Set when the Lua has a malformed pin: the repair cannot run until it is fixed. */
  invalidPinLine?: number | null;
}

/**
 * Confirmation body for removing an installed game's Lua.
 *
 * The Lua is the DLL's ownership/depot trigger, not the game's install: a
 * legitimate owner who used it for DLC goes back to the base game, while an
 * unowned install loses access to the content Steam already downloaded.
 */
const removeLuaWarning = (name: string) =>
  `This deletes the Lua for ${name} from Steam's stplug-in folder.\n\n` +
  "If you don't legitimately own this game on Steam, it will show as PURCHASE and can no longer be launched or updated until the Lua is installed again. If you own it, the game keeps working, but any DLC the Lua unlocked will show as PURCHASE.\n\n" +
  'You can install the Lua again later from the Store.\n\nContinue?';

/**
 * Human-readable one-liner for the per-game repair report, with its severity.
 *
 * A Lua that cannot load is a failure of the repair, not a success: it is
 * reported as an error so the Library alert shows it in red, and it names the
 * action that fixes it (Modify) instead of leaving the user at a dead end.
 */
const summarizeManifestRepair = (
  report: GameManifestSyncReport
): { text: string; type: 'info' | 'success' | 'error' } => {
  if (report.invalidPinLine) {
    return {
      text: `This game's Lua has an invalid pin at line ${report.invalidPinLine}, so AetherDLL ignores the whole file. Open Modify and repair that line.`,
      type: 'error',
    };
  }
  const acfNote =
    report.acfRepaired > 0
      ? `Restored Steam's install record for ${report.acfRepaired} depot(s) pointing at a manifest that no longer exists. `
      : '';
  if (report.skipped || report.pins === 0) {
    return {
      text: `${acfNote}No manifest pins found for this game.`,
      type: report.acfRepaired > 0 ? 'success' : 'info',
    };
  }
  const restored = report.restored ?? 0;
  if (report.generated === 0) {
    if (restored > 0) {
      return {
        text: `${acfNote}Restored ${restored} of ${report.pins} pinned manifest(s) from local backup into depotcache.`,
        type: 'success',
      };
    }
    return {
      text: `${acfNote}All ${report.pins} pinned manifest(s) are already in depotcache; nothing to repair.`,
      type: 'success',
    };
  }
  if (restored > 0) {
    return {
      text: `${acfNote}Restored ${restored} from local backup and repaired ${report.generated} of ${report.pins} pinned manifest(s) (${report.installed} installed into depotcache).`,
      type: 'success',
    };
  }
  return {
    text: `${acfNote}Repaired ${report.generated} of ${report.pins} pinned manifest(s) and installed ${report.installed} into depotcache.`,
    type: 'success',
  };
};

/** Report returned by the backend `export_game_bundle` command. */
interface GameBundleExportReport {
  /** Absolute path of the ZIP written into Downloads. */
  path: string;
  pins: number;
  manifestsIncluded: number;
  manifestsGenerated: number;
  /** Pins with no manifest anywhere, as `depot:gid`. */
  manifestsMissing: string[];
  generationError?: string | null;
}

/**
 * One-liner for the bundle export, with its severity.
 *
 * Missing pins are not a failure — the ZIP still holds the Lua and every
 * manifest that exists — but they must be named: the user asked for a copy of
 * the game's pinned files and would otherwise believe it is complete.
 */
const summarizeBundleExport = (report: GameBundleExportReport): { text: string; type: 'info' | 'success' } => {
  const contents =
    report.manifestsIncluded === 0
      ? 'the Lua only'
      : `${report.manifestsIncluded} of ${report.pins} pinned manifest(s)` +
        (report.manifestsGenerated > 0 ? `, ${report.manifestsGenerated} generated via Hubcap` : '');
  const parts = [`Saved ${report.path} (${contents}).`];
  if (report.manifestsMissing.length > 0) {
    parts.push(
      `${report.manifestsMissing.length} pinned manifest(s) are missing` +
        (report.generationError ? ` and could not be generated: ${report.generationError}` : ' and were not included') +
        '.'
    );
  }
  return {
    text: parts.join(' '),
    type: report.manifestsMissing.length > 0 ? 'info' : 'success',
  };
};

/**
 * Failure of the per-game update toggle, phrased for the person who has to
 * solve it.
 *
 * The backend refuses to enable updates while the Lua holds a malformed pin
 * (enabling them would comment the pins back in and hand Steam a file
 * AetherDLL cannot load), so the message must point at the repair instead of
 * leaving a raw command error with no next step.
 */
const describeUpdateToggleFailure = (error: string, enabling: boolean): string => {
  const action = enabling ? 'enable' : 'disable';
  if (/Invalid setManifestid call at Lua line (\d+)/.test(error)) {
    return `Cannot ${action} updates for this game: ${error} Open Modify and repair that line first.`;
  }
  return `Failed to update version pin state: ${error}`;
};

interface LibraryGameActionsModalProps {
  game: LibraryActionGame;
  isProcessing: boolean;
  onClose: () => void;
  onStatus: (message: string, type: 'info' | 'success' | 'error') => void;
  onRefresh: () => void;
  onOpenVersionEditor: (game: LibraryActionGame) => void;
}

export const LibraryGameActionsModal = ({
  game,
  isProcessing,
  onClose,
  onStatus,
  onRefresh,
  onOpenVersionEditor,
}: LibraryGameActionsModalProps) => {
  const { games, queryGameState, invalidateGameState } = useLibraryGames();
  /**
   * Pins this game's Lua still needs repaired: malformed `setManifestid` calls
   * that the script engine executes, which is what makes AetherDLL reject the
   * whole file. Read from the current Library scan when the game is in it (the
   * object handed to the popup is a snapshot taken when the card was clicked),
   * falling back to that snapshot. Commented-out bad calls do not count: they
   * only come back when updates are enabled, and the button is disabled then.
   */
  const hasPinsToFix = (games.find((entry) => entry.appId === game.appId)?.luaIssues ?? game.luaIssues ?? []).some(
    (issue) => issue.active !== false
  );
  /**
   * The card hands over a snapshot taken when it was clicked, and the Library
   * keeps scanning behind this popup: a game Steam finished installing while it
   * was open must become actionable without reopening the card.
   */
  const liveGame = resolveLiveGame(games, game) ?? game;
  const liveInstalled = liveGame.installed;
  const liveInstalling = liveGame.installing;
  const [updatesEnabled, setUpdatesEnabled] = useState(false);
  const [isBusy, setIsBusy] = useState(false);
  const [showAchievements, setShowAchievements] = useState(false);
  const [showOnlineChoice, setShowOnlineChoice] = useState(false);
  const [showOnlinePanel, setShowOnlinePanel] = useState(false);
  const [onlineBusy, setOnlineBusy] = useState(false);
  const [aetherOnline, setAetherOnline] = useState(false);
  const [uco2Online, setUco2Online] = useState(false);
  const [ofmePresent, setOfmePresent] = useState(false);
  const [uco2FilesPresent, setUco2FilesPresent] = useState(false);
  const [showOnline, setShowOnline] = useState(false);
  const [aetherExcluded, setAetherExcluded] = useState(false);
  const [presenceDefaultShowOnline, setPresenceDefaultShowOnline] = useState(true);
  // OFME "Clean" (removes the online-fix.me files AND the UCOnline2 files).
  const [cleanConfirm, setCleanConfirm] = useState<string | null>(null);
  const [cleanWarning, setCleanWarning] = useState<string | null>(null);
  const [cleanBusy, setCleanBusy] = useState(false);
  // Installed games get the ownership warning before their Lua is deleted;
  // Lua-only games (nothing on disk to break) remove immediately.
  const [showRemoveConfirm, setShowRemoveConfirm] = useState(false);
  const [showSafetyDrawer, setShowSafetyDrawer] = useState(false);
  const cloud = useCloudSaves(onStatus);
  const cloudAppState = cloud.getAppState(game.id);
  const cloudReady = cloud.status?.enabled && cloud.status.setupState === 'ready';
  const [uco2InstallStatus, setUco2InstallStatus] = useState<ExternalToolStatus | null>(null);
  const disabled = isProcessing || isBusy || onlineBusy || cleanBusy;
  // An open child popup (online choice / UCO2 panel / cleanup / remove
  // confirm) disables THIS popup's dismiss: ESC and outside clicks close only
  // the topmost child in the Modify → Online → UCO2 chain, which steps down one
  // level at a time without ever closing everything.
  const childPopupOpen =
    showOnlineChoice ||
    showOnlinePanel ||
    showAchievements ||
    cleanConfirm !== null ||
    cleanWarning !== null ||
    showRemoveConfirm ||
    uco2InstallStatus !== null;

  const refreshUpdateState = async () => {
    try {
      // Served through the shared provider cache: the StrictMode double mount,
      // the actions popup and the version editor all share one backend read.
      const state = await queryGameState<boolean>(Number(game.appId), 'get_lua_game_update_state');
      setUpdatesEnabled(Boolean(state));
    } catch {
      setUpdatesEnabled(false);
    }
  };

  useEffect(() => {
    refreshUpdateState();
  }, [game.appId]);

  useModalDismiss(onClose, disabled || childPopupOpen);

  const handleToggleUpdates = async () => {
    setIsBusy(true);
    const nextEnabled = !updatesEnabled;
    try {
      const result: string = await invoke('set_lua_game_updates_enabled', {
        appId: Number(game.appId),
        enabled: nextEnabled,
      });
      setUpdatesEnabled(nextEnabled);
      // This game's Lua just changed: drop its cached answers immediately
      // (the backend invalidation and the following scan would clear them a
      // moment later, but the toast must never describe stale rows).
      invalidateGameState(Number(game.appId));
      // The command emits a backend invalidation too; request the shared scan
      // directly for immediate feedback if the WebView event transport lags.
      onRefresh();
      onStatus(result, 'success');
    } catch (err: unknown) {
      onStatus(describeUpdateToggleFailure(toErrorMessage(err), nextEnabled), 'error');
    } finally {
      setIsBusy(false);
    }
  };

  const handleRepairManifests = async () => {
    setIsBusy(true);
    try {
      // Local-first on the backend: backup/config hits are restored into
      // depotcache first; only genuinely absent manifests use the Hubcap key.
      const report = await invoke<GameManifestSyncReport>('sync_hubcap_game_manifest', {
        appId: Number(game.appId),
      });
      invalidateGameState(Number(game.appId));
      const summary = summarizeManifestRepair(report);
      onStatus(summary.text, summary.type);
    } catch (err: unknown) {
      onStatus(`Failed to repair manifests: ${toErrorMessage(err)}`, 'error');
    } finally {
      setIsBusy(false);
    }
  };

  const handleDownloadBundle = async () => {
    setIsBusy(true);
    try {
      // The backend resolves the game's Lua and each pin locally first and,
      // for anything absent, through the same Hubcap path as Repair manifests.
      const report = await invoke<GameBundleExportReport>('export_game_bundle', {
        appId: Number(game.appId),
        gameName: game.name,
      });
      const summary = summarizeBundleExport(report);
      onStatus(summary.text, summary.type);
    } catch (err: unknown) {
      onStatus(`Export failed: ${toErrorMessage(err)}`, 'error');
    } finally {
      setIsBusy(false);
    }
  };

  const performRemove = async () => {
    setIsBusy(true);
    try {
      const result: string = await invoke('remove_lua_game_from_library', {
        appId: Number(game.appId),
      });
      onStatus(result, 'success');
      setShowRemoveConfirm(false);
      onClose();
      onRefresh();
    } catch (err: unknown) {
      setShowRemoveConfirm(false);
      onStatus(`Failed to remove game from library: ${toErrorMessage(err)}`, 'error');
    } finally {
      setIsBusy(false);
    }
  };

  const requestRemove = () => {
    if (liveInstalled) {
      setShowRemoveConfirm(true);
      return;
    }
    void performRemove();
  };

  // Read-only: the ONLINE popup reports the presence settings the game already
  // has. Opening it must never change them — an on-disk spoof already displays
  // as None through `currentPresenceMode`, while a change happens only when the
  // user picks a mode.
  const refreshOnlineStates = async () => {
    try {
      // Parallel checks. UCO2 is read from get_online_status — the state record
      // written by the panel (Engine::status: record present + ini/dll
      // actually on disk). NOT is_uco2_active: that probe reads union-crax.ini,
      // a RUNTIME file UCO2 leaves on disk even after Disable → a false
      // "always active" that blocked Online Aether.
      // 'broken' (record without files) counts as inactive for the gate.
      const [aetherOnRaw, uco2Status, showOnRaw, excludedOnRaw, defaultShowOnline, foreign] = await Promise.all([
        invoke<boolean>('get_aetheronline', { appId: Number(game.appId) }),
        invoke<OnlineStatus>('get_online_status', { appId: Number(game.appId) }),
        invoke<boolean>('get_aether_showonline', { appId: Number(game.appId) }),
        invoke<boolean>('get_aether_excluded', { appId: Number(game.appId) }),
        invoke<boolean>('get_presence_default_mode'),
        invoke<{ ofme: boolean; uco2: boolean }>('inspect_foreign_online', { appId: Number(game.appId) }),
      ]);
      const aetherOn = Boolean(aetherOnRaw);
      const ofme = Boolean(foreign?.ofme);
      const uco2Files = Boolean(foreign?.uco2);
      const uco2On = uco2Status?.state === 'enabled' || uco2Files;
      const defaultOn = defaultShowOnline !== false;
      const showOn = Boolean(showOnRaw);
      const excludedOn = Boolean(excludedOnRaw);

      setAetherOnline(aetherOn);
      setUco2Online(uco2On);
      setOfmePresent(ofme);
      setUco2FilesPresent(uco2Files);
      setShowOnline(showOn);
      setAetherExcluded(excludedOn);
      setPresenceDefaultShowOnline(defaultOn);
    } catch {
      // Keep the previous state on failure.
    }
  };

  const handleOpenOnline = async () => {
    await refreshOnlineStates();
    setShowOnlineChoice(true);
  };

  const currentPresenceMode: AppPresenceMode = resolveEffectivePresenceMode(
    aetherOnline,
    showOnline,
    aetherExcluded,
    presenceDefaultShowOnline,
    ofmePresent || uco2Online || uco2FilesPresent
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
      const args: PresenceToggleArgs = { appId: Number(game.appId), enabled: true };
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
          appId: Number(game.appId),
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
    if (!uco2Online && !uco2FilesPresent) {
      try {
        const toolStatus = await invoke<ExternalToolStatus>('get_external_tool_status', {
          toolId: 'uco2',
        });
        if (toolStatus.state !== 'ready') {
          setUco2InstallStatus(toolStatus);
          return;
        }
      } catch (err: unknown) {
        onStatus(`Failed to check UCOnline2 status: ${toErrorMessage(err)}`, 'error');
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
        appId: Number(game.appId),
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

  return (
    // Outside clicks are ignored while a child popup is open: the click
    // belongs to that popup, which closes itself and returns here.
    <div className="modal-overlay" onClick={disabled || childPopupOpen ? undefined : onClose}>
      <div className="modal-container game-action-modal" onClick={(e) => e.stopPropagation()}>
        <div className="game-action-hero-wrap">
          <GameHeroImage appId={game.appId} name={game.name} canonicalUrl={game.heroImageUrl || game.imageUrl} />
          <button
            type="button"
            className="game-action-hero-close"
            onClick={onClose}
            disabled={disabled}
            aria-label="Close"
            title="Close"
          >
            <svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true" focusable="false">
              <path
                d="M5 5 L19 19 M19 5 L5 19"
                stroke="currentColor"
                strokeWidth="2.6"
                strokeLinecap="round"
                fill="none"
              />
            </svg>
          </button>
        </div>

        <div className="game-action-body">
          <div className="game-action-row">
            <div className="game-action-grid">
              {/* Each button is wrapped so the tooltip still appears when the
                  button itself is disabled (Chromium/WebView2 suppress hover on
                  disabled controls, so the title must live on the wrapper). */}
              <span className="game-action-btn-wrap">
                <button className="game-action-btn" onClick={handleToggleUpdates} disabled={disabled}>
                  {updatesEnabled ? 'Disable Update' : 'Enable Update'}
                </button>
              </span>
              <span
                className="game-action-btn-wrap"
                title={updatesEnabled ? 'Disable updates to change version' : undefined}
              >
                <button
                  className={`game-action-btn${hasPinsToFix ? ' fix-pins-outline' : ''}`}
                  onClick={() => onOpenVersionEditor(game)}
                  disabled={disabled || updatesEnabled}
                >
                  Change Version
                </button>
              </span>
              <span
                className="game-action-btn-wrap"
                title={!liveInstalled ? 'Online requires the game to be installed in Steam first' : undefined}
              >
                <button className="game-action-btn" onClick={handleOpenOnline} disabled={disabled || !liveInstalled}>
                  ONLINE
                </button>
              </span>
              <span
                className="game-action-btn-wrap"
                title={
                  liveInstalling
                    ? 'Steam is still writing this game; wait for the download to finish'
                    : 'Remove Lua from Aether Library'
                }
              >
                <button
                  className="game-action-btn danger"
                  onClick={requestRemove}
                  disabled={disabled || liveInstalling}
                >
                  Remove
                </button>
              </span>
            </div>
            <span className="game-action-icon-col">
              {/* The `title` lives on the wrapper too: WebView2 suppresses
                  hover on disabled controls, so the hint must survive the
                  button being disabled. */}
              <span className="game-action-icon-wrap" title="View, unlock, or lock Steam achievements for this game">
                <button
                  className="game-action-btn game-action-icon-btn"
                  onClick={() => setShowAchievements(true)}
                  disabled={disabled}
                  aria-label="Achievements"
                  title="Achievements"
                >
                  <TrophyIcon size={18} />
                </button>
              </span>
              <span
                className="game-action-icon-wrap"
                title="Restore from backup or regenerate via Hubcap every manifest referenced by this game's Lua"
              >
                <button
                  className="game-action-btn game-action-icon-btn"
                  onClick={handleRepairManifests}
                  disabled={disabled}
                  aria-label="Repair manifests"
                  title="Repair manifests"
                >
                  <WrenchIcon size={18} />
                </button>
              </span>
              <span
                className="game-action-icon-wrap"
                title="Save this game's Lua and pinned manifests as a .zip in Downloads"
              >
                <button
                  className="game-action-btn game-action-icon-btn"
                  onClick={handleDownloadBundle}
                  disabled={disabled}
                  aria-label="Export Lua and manifests"
                  title="Export Lua and manifests"
                >
                  <DownloadIcon size={18} />
                </button>
              </span>
            </span>
          </div>
          {cloudReady && (
            <div className="cloud-game-controls">
              <div className="cloud-game-controls-row">
                <span className="cloud-game-status-badge">
                  {cloud.busy && cloud.progress?.totalBytes
                    ? `Syncing ${Math.round((cloud.progress.transferredBytes / cloud.progress.totalBytes) * 100)}%`
                    : cloudAppState?.lastSyncedAt
                      ? `Cloud synced: ${new Date(cloudAppState.lastSyncedAt * 1000).toLocaleString()}`
                      : 'Cloud: not synced yet'}
                </span>
                <button
                  type="button"
                  className="game-action-btn"
                  disabled={disabled || cloud.busy}
                  onClick={() => void cloud.backupGame(game.id)}
                >
                  Backup now
                </button>
                <button
                  type="button"
                  className="game-action-btn"
                  disabled={disabled || cloud.busy}
                  onClick={() => void cloud.restoreGame(game.id)}
                >
                  Restore from cloud
                </button>
                <button
                  type="button"
                  className="game-action-btn"
                  disabled={disabled || cloud.busy}
                  onClick={() => {
                    const next = !showSafetyDrawer;
                    setShowSafetyDrawer(next);
                    if (next) void cloud.loadSafetyBackups(game.id);
                  }}
                >
                  Safety backups
                </button>
              </div>
              {showSafetyDrawer && (
                <div className="cloud-safety-drawer">
                  {cloud.safetyBackups.length === 0 ? (
                    <span className="cloud-safety-empty">No pre-restore safety backups yet.</span>
                  ) : (
                    cloud.safetyBackups.map((snap) => (
                      <div key={snap.snapshotId} className="cloud-safety-row">
                        <span>
                          {snap.snapshotId} ({new Date(snap.createdAt * 1000).toLocaleString()})
                        </span>
                        <button
                          type="button"
                          className="game-action-btn"
                          disabled={cloud.busy}
                          onClick={() => void cloud.restoreSafetyBackup(game.id, snap.snapshotId)}
                        >
                          Restore snapshot
                        </button>
                      </div>
                    ))
                  )}
                </div>
              )}
            </div>
          )}
        </div>
      </div>

      {showOnlineChoice && (
        <OnlineChoiceModal
          game={game}
          mode={currentPresenceMode}
          uco2Enabled={uco2Online}
          ofmePresent={ofmePresent}
          uco2FilesPresent={uco2FilesPresent}
          busy={onlineBusy || cleanBusy || cleanConfirm !== null || cleanWarning !== null || uco2InstallStatus !== null}
          onSelectMode={handleSelectPresenceMode}
          onOpenUco2Panel={handleOpenUco2Panel}
          onClean={() => void runClean(false)}
          onClose={() => setShowOnlineChoice(false)}
        />
      )}
      {showOnlinePanel && <OnlinePanel game={game} onClose={handleCloseUco2Panel} />}
      {showAchievements && (
        <AchievementsModal
          appId={game.id}
          gameName={liveGame.name}
          onClose={() => setShowAchievements(false)}
          onStatus={onStatus}
        />
      )}

      {cleanConfirm && (
        <CleanupModal
          mode="confirm"
          title="Remove crack and UCOnline2 files?"
          text={cleanConfirm}
          busy={cleanBusy}
          onConfirm={() => void runClean(true)}
          onClose={() => setCleanConfirm(null)}
        />
      )}
      {cleanWarning && (
        <CleanupModal mode="warning" title="Files removed" text={cleanWarning} onClose={() => setCleanWarning(null)} />
      )}
      {showRemoveConfirm && (
        <CleanupModal
          mode="confirm"
          title="Remove Lua from Aether Library?"
          text={removeLuaWarning(game.name)}
          busy={isBusy}
          onConfirm={() => void performRemove()}
          onClose={() => setShowRemoveConfirm(false)}
        />
      )}
      {uco2InstallStatus && (
        <ExternalToolInstallModal
          status={uco2InstallStatus}
          onInstalled={() => setUco2InstallStatus(null)}
          onCancel={() => setUco2InstallStatus(null)}
        />
      )}
      {cloud.conflict && (
        <CloudConflictModal
          gameName={liveGame.name}
          conflict={cloud.conflict}
          busy={cloud.busy}
          onResolve={(resolution) => void cloud.resolveConflict(resolution)}
          onClose={cloud.dismissConflict}
        />
      )}
      {cloud.pendingSteamClose && (
        <SteamCloseConfirmModal onConfirm={() => void cloud.confirmSteamClose()} onCancel={cloud.cancelSteamClose} />
      )}
    </div>
  );
};
