import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { GameHeroImage } from '../ui/GameHeroImage';
import { DownloadIcon, TrophyIcon, WrenchIcon } from '../ui/icons';
import { useLibraryGames, type LuaManifestIssue } from '../hooks/useLibraryGames';
import { useModalDismiss } from '../hooks/useModalDismiss';
import { AchievementsModal } from './AchievementsModal';
import { OnlinePanel } from './OnlinePanel';
import { OnlineChoiceModal } from './OnlineChoiceModal';
import { GameRepairModal } from './GameRepairModal';
import { CleanupModal } from './CleanupModal';
import { SteamCloseConfirmModal } from './SteamCloseConfirmModal';
import { ExternalToolInstallModal } from './ExternalToolInstallModal';
import {
  describeUpdateToggleFailure,
  removeLuaWarning,
  summarizeBundleExport,
  summarizeManifestRepair,
  type GameBundleExportReport,
  type GameDownloadStagingRepairReport,
  type GameManifestSyncReport,
  type GameUpdateStateRepairReport,
  type OfflineRepairAction,
} from './libraryGameActions/gameActionReports';
import { useOnlinePresenceController } from './libraryGameActions/useOnlinePresenceController';
import { toErrorMessage } from '../util/errors';
import { resolveLiveGame } from '../util/library';
import { checkGameRunning } from '../util/gameGuard';
import { toast } from '../ui/toastStore';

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
  const [showRepairModal, setShowRepairModal] = useState(false);
  const [pendingOfflineRepair, setPendingOfflineRepair] = useState<OfflineRepairAction | null>(null);
  // Installed games get the ownership warning before their Lua is deleted;
  // Lua-only games (nothing on disk to break) remove immediately.
  const [showRemoveConfirm, setShowRemoveConfirm] = useState(false);

  const mountedRef = useRef(true);
  const updateStateSeqRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const online = useOnlinePresenceController({
    appId: game.appId,
    gameName: game.name,
    liveInstalled,
    mountedRef,
    onStatus,
  });

  const disabled = isProcessing || isBusy || online.onlineBusy || online.cleanBusy;
  // An open child popup (online choice / UCO2 panel / cleanup / remove
  // confirm) disables THIS popup's dismiss: ESC and outside clicks close only
  // the topmost child in the Modify → Online → UCO2 chain, which steps down one
  // level at a time without ever closing everything.
  const childPopupOpen =
    online.showOnlineChoice ||
    online.showOnlinePanel ||
    showAchievements ||
    showRepairModal ||
    pendingOfflineRepair !== null ||
    online.cleanConfirm !== null ||
    online.cleanWarning !== null ||
    showRemoveConfirm ||
    online.uco2InstallStatus !== null;

  const refreshUpdateState = async () => {
    const seq = ++updateStateSeqRef.current;
    try {
      // Served through the shared provider cache: the StrictMode double mount,
      // the actions popup and the version editor all share one backend read.
      const state = await queryGameState<boolean>(Number(game.appId), 'get_lua_game_update_state');
      if (mountedRef.current && seq === updateStateSeqRef.current) {
        setUpdatesEnabled(Boolean(state));
      }
    } catch {
      if (mountedRef.current && seq === updateStateSeqRef.current) {
        setUpdatesEnabled(false);
      }
    }
  };

  useEffect(() => {
    void refreshUpdateState();
  }, [game.appId]);

  useModalDismiss(onClose, disabled || childPopupOpen);

  const handleToggleUpdates = async () => {
    if (await checkGameRunning(game.appId, game.name)) {
      return;
    }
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
    if (await checkGameRunning(game.appId, game.name)) {
      return;
    }
    setShowRepairModal(false);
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

  const performOfflineRepair = async (action: OfflineRepairAction, allowSteamKill: boolean) => {
    setPendingOfflineRepair(null);
    setShowRepairModal(false);
    setIsBusy(true);
    try {
      if (action === 'reset-update') {
        const report = await invoke<GameUpdateStateRepairReport>('reset_game_update_state', {
          appId: Number(game.appId),
          allowSteamKill,
        });
        invalidateGameState(Number(game.appId));
        onStatus(report.message, 'success');
      } else {
        const report = await invoke<GameDownloadStagingRepairReport>('clear_game_download_staging', {
          appId: Number(game.appId),
          allowSteamKill,
        });
        invalidateGameState(Number(game.appId));
        onStatus(report.message, 'success');
      }
      onRefresh();
    } catch (err: unknown) {
      const msg = toErrorMessage(err);
      if (!allowSteamKill && msg.startsWith('STEAM_RUNNING:')) {
        setPendingOfflineRepair(action);
      } else {
        const label = action === 'reset-update' ? 'reset update state' : 'clear staging';
        onStatus(`Failed to ${label}: ${msg}`, 'error');
      }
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

  const requestRemove = async () => {
    if (liveInstalling) {
      toast.error('Steam is still writing this game; wait for the download to finish.');
      return;
    }
    if (await checkGameRunning(game.appId, game.name)) {
      return;
    }
    if (liveInstalled) {
      setShowRemoveConfirm(true);
      return;
    }
    void performRemove();
  };

  const handleOpenVersionEditor = async () => {
    if (updatesEnabled) {
      toast.error('Disable updates first to change version.');
      return;
    }
    if (await checkGameRunning(game.appId, game.name)) {
      return;
    }
    onOpenVersionEditor(game);
  };

  const handleOpenAchievements = async () => {
    if (await checkGameRunning(game.appId, game.name)) {
      return;
    }
    setShowAchievements(true);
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
              <span className="game-action-btn-wrap">
                <button className="game-action-btn" onClick={() => void handleToggleUpdates()} disabled={disabled}>
                  {updatesEnabled ? 'Disable Update' : 'Enable Update'}
                </button>
              </span>
              <span className="game-action-btn-wrap">
                <button
                  className={`game-action-btn${hasPinsToFix ? ' fix-pins-outline' : ''}`}
                  onClick={() => void handleOpenVersionEditor()}
                  disabled={disabled}
                >
                  Change Version
                </button>
              </span>
              <span className="game-action-btn-wrap">
                <button className="game-action-btn" onClick={() => void online.handleOpenOnline()} disabled={disabled}>
                  ONLINE
                </button>
              </span>
              <span className="game-action-btn-wrap">
                <button className="game-action-btn danger" onClick={() => void requestRemove()} disabled={disabled}>
                  Remove
                </button>
              </span>
            </div>
            <span className="game-action-icon-col">
              <span className="game-action-icon-wrap" title="View, unlock, or lock Steam achievements for this game">
                <button
                  className="game-action-btn game-action-icon-btn"
                  onClick={() => void handleOpenAchievements()}
                  disabled={disabled}
                  aria-label="Achievements"
                  title="Achievements"
                >
                  <TrophyIcon size={18} />
                </button>
              </span>
              <span
                className="game-action-icon-wrap"
                title="Repair manifests, stuck updates, or download staging for this game"
              >
                <button
                  className="game-action-btn game-action-icon-btn"
                  onClick={() => setShowRepairModal(true)}
                  disabled={disabled}
                  aria-label="Repair game"
                  title="Repair game"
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
        </div>
      </div>

      {online.showOnlineChoice && (
        <OnlineChoiceModal
          game={game}
          mode={online.currentPresenceMode}
          uco2Enabled={online.uco2Online}
          ofmePresent={online.ofmePresent}
          uco2FilesPresent={online.uco2FilesPresent}
          busy={
            online.onlineBusy ||
            online.cleanBusy ||
            online.cleanConfirm !== null ||
            online.cleanWarning !== null ||
            online.uco2InstallStatus !== null
          }
          onSelectMode={online.handleSelectPresenceMode}
          onOpenUco2Panel={online.handleOpenUco2Panel}
          onClean={() => void online.runClean(false)}
          onClose={() => online.setShowOnlineChoice(false)}
        />
      )}
      {online.showOnlinePanel && <OnlinePanel game={game} onClose={online.handleCloseUco2Panel} />}
      {showRepairModal && (
        <GameRepairModal
          game={game}
          installed={liveInstalled}
          installing={liveInstalling}
          busy={disabled || pendingOfflineRepair !== null}
          onRepairManifests={() => void handleRepairManifests()}
          onFixStuckUpdate={() => void performOfflineRepair('reset-update', false)}
          onClearDownloadStaging={() => void performOfflineRepair('clear-staging', false)}
          onClose={() => setShowRepairModal(false)}
        />
      )}
      {pendingOfflineRepair && (
        <SteamCloseConfirmModal
          onConfirm={() => void performOfflineRepair(pendingOfflineRepair, true)}
          onCancel={() => setPendingOfflineRepair(null)}
        />
      )}
      {showAchievements && (
        <AchievementsModal
          appId={game.id}
          gameName={liveGame.name}
          onClose={() => setShowAchievements(false)}
          onStatus={onStatus}
        />
      )}

      {online.cleanConfirm && (
        <CleanupModal
          mode="confirm"
          title="Remove crack and UCO2 files?"
          text={online.cleanConfirm}
          busy={online.cleanBusy}
          onConfirm={() => void online.runClean(true)}
          onClose={() => online.setCleanConfirm(null)}
        />
      )}
      {online.cleanWarning && (
        <CleanupModal
          mode="warning"
          title="Files removed"
          text={online.cleanWarning}
          onClose={() => online.setCleanWarning(null)}
        />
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
      {online.uco2InstallStatus && (
        <ExternalToolInstallModal
          status={online.uco2InstallStatus}
          onInstalled={() => online.setUco2InstallStatus(null)}
          onCancel={() => online.setUco2InstallStatus(null)}
        />
      )}
    </div>
  );
};
