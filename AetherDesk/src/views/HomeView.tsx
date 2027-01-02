import { useCallback, useEffect, useMemo, useRef, useState, memo } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { InstalledGame, useLibraryGames } from '../hooks/useLibraryGames';
import { AddDlcModal } from '../modals/AddDlcModal';
import { CrackModal, CrackTargetGame } from '../modals/CrackModal';
import { FindCrackModal } from '../modals/FindCrackModal';
import {
  LuaToolsFixesModal,
  type LuaToolsAuthStatus,
  type LuaToolsFix,
  type LuaToolsFixesResponse,
} from '../modals/LuaToolsFixesModal';
import { ManageCrackModal } from '../modals/ManageCrackModal';
import { CleanupModal } from '../modals/CleanupModal';
import { AntivirusExclusionModal } from '../modals/AntivirusExclusionModal';
import { ExternalToolInstallModal } from '../modals/ExternalToolInstallModal';
import type { SteamDlcTargetGame } from '../types/dlc';
import type { ExternalToolStatus } from '../types/externalTools';
import { SearchSuggest, moveSuggestIndex } from '../ui/SearchSuggest';
import { toast } from '../ui/toastStore';
import { filterAndSortGames } from '../util/search';
import { toErrorMessage } from '../util/errors';
import { resolveLiveGame } from '../util/library';
import { checkGameRunning } from '../util/gameGuard';

const MAX_VISIBLE_RESULTS = 5;

type HomeResource = 'ofme' | 'gcw' | 'csrinru';

interface CrackStatus {
  hasAppliedCrack: boolean;
}

const EMPTY_CRACK_STATUS: CrackStatus = {
  hasAppliedCrack: false,
};

interface SteamlessRunResult {
  success: boolean;
  cancelled: boolean;
  message: string;
  exePath?: string;
  backupPath?: string;
  stdoutTail: string;
  stderrTail: string;
}

export const HomeView = memo(function HomeView() {
  const { games, isLoading } = useLibraryGames();
  const [steamTargets, setSteamTargets] = useState<SteamDlcTargetGame[]>([]);
  const [query, setQuery] = useState('');
  const [selectedGame, setSelectedGame] = useState<InstalledGame | null>(null);

  useEffect(() => {
    invoke<SteamDlcTargetGame[]>('list_dlc_target_games')
      .then((items) => setSteamTargets(Array.isArray(items) ? items : []))
      .catch(() => {
        // Fall back to Lua library games if Steam scan is unavailable.
      });
  }, [games]);

  const allHomeGames = useMemo<InstalledGame[]>(() => {
    const byId = new Map<number, InstalledGame>();
    for (const g of games) {
      byId.set(g.id, g);
    }
    for (const t of steamTargets) {
      if (!byId.has(t.id) && t.installed) {
        byId.set(t.id, {
          id: t.id,
          name: t.name,
          appId: t.appId,
          installDir: t.installDir,
          libraryPath: t.libraryPath,
          gamePath: t.gamePath,
          installed: t.installed,
          installing: t.installing,
        });
      }
    }
    return Array.from(byId.values()).sort((a, b) => a.name.localeCompare(b.name));
  }, [games, steamTargets]);

  /**
   * Install state, read live: the search result is a snapshot taken when it was
   * picked, and the Library keeps scanning behind this view. A game Steam
   * finishes installing must become actionable without re-searching it.
   */
  const liveGame = resolveLiveGame(allHomeGames, selectedGame);
  const [isSearchOpen, setIsSearchOpen] = useState(false);
  const [activeResultIndex, setActiveResultIndex] = useState<number | null>(null);
  const [isSteamlessRunning, setIsSteamlessRunning] = useState(false);
  // Drop-zone Apply Crack modal target.
  const [crackTarget, setCrackTarget] = useState<CrackTargetGame | null>(null);
  // Manage Crack modal target (game has an active applied crack).
  const [manageCrackTarget, setManageCrackTarget] = useState<CrackTargetGame | null>(null);
  const [crackRemovalWarning, setCrackRemovalWarning] = useState<string | null>(null);
  const [crackStatus, setCrackStatus] = useState<CrackStatus>(EMPTY_CRACK_STATUS);
  const crackProbeSeqRef = useRef(0);
  const [showFindCrack, setShowFindCrack] = useState(false);
  const [luaToolsFixesModal, setLuaToolsFixesModal] = useState<{
    appId: number;
    gameName: string;
    fixes: LuaToolsFix[];
  } | null>(null);
  const luaToolsFetchSeqRef = useRef(0);
  const [steamlessInstallStatus, setSteamlessInstallStatus] = useState<ExternalToolStatus | null>(null);
  const [showAddDlc, setShowAddDlc] = useState(false);
  const searchPanelRef = useRef<HTMLDivElement | null>(null);

  const refreshCrackStatus = useCallback(async (appId: number) => {
    const seq = ++crackProbeSeqRef.current;
    try {
      const status = await invoke<CrackStatus>('get_crack_status', { appId });
      if (seq === crackProbeSeqRef.current) {
        setCrackStatus({
          hasAppliedCrack: Boolean(status?.hasAppliedCrack),
        });
      }
    } catch {
      if (seq === crackProbeSeqRef.current) {
        setCrackStatus(EMPTY_CRACK_STATUS);
      }
    }
  }, []);

  useEffect(() => {
    crackProbeSeqRef.current += 1;
    luaToolsFetchSeqRef.current += 1;
    setCrackStatus(EMPTY_CRACK_STATUS);
    setLuaToolsFixesModal(null);
    if (liveGame?.installed) {
      void refreshCrackStatus(liveGame.id);
    }
    return () => {
      crackProbeSeqRef.current += 1;
      luaToolsFetchSeqRef.current += 1;
    };
  }, [liveGame?.id, liveGame?.installed, refreshCrackStatus]);

  const openLuaToolsCrack = useCallback(async (target: InstalledGame) => {
    const seq = ++luaToolsFetchSeqRef.current;
    try {
      const auth = await invoke<LuaToolsAuthStatus>('get_luatools_auth_status');
      if (seq !== luaToolsFetchSeqRef.current) return;
      if (!auth?.signedIn) {
        toast.error('You must be signed in to LuaTools first.');
        return;
      }

      const response = await invoke<LuaToolsFixesResponse | null>('fetch_luatools_fixes', {
        appId: target.id,
      });
      if (seq !== luaToolsFetchSeqRef.current) return;
      const available = (response?.fixes ?? []).filter((fix) => fix.hasFix || fix.hasManifest);
      if (available.length === 0) {
        toast.error('LuaTools does not have a crack for this game.');
        return;
      }
      setLuaToolsFixesModal({
        appId: target.id,
        gameName: target.name,
        fixes: available,
      });
    } catch (err: unknown) {
      if (seq !== luaToolsFetchSeqRef.current) return;
      toast.error(toErrorMessage(err));
    }
  }, []);

  /**
   * Entry point after antivirus gate: probe crack state fresh, then route to
   * Manage Crack (active crack) or the drop-zone modal.
   */
  const beginCrackFlow = async (target: CrackTargetGame) => {
    // Mirror of the Steamless guard (and of the backend's own
    // `resolve_installed_game`): Apply Crack needs the game files on disk, so
    // the message names the requirement instead of failing deep in the
    // pipeline. A game Steam is still writing is not ready yet either.
    if (!liveGame?.installed) {
      toast.error('Apply Crack requires the selected game to be installed locally.');
      return;
    }
    const seq = ++crackProbeSeqRef.current;
    try {
      const status = await invoke<CrackStatus>('get_crack_status', {
        appId: Number(target.appId),
      });
      if (seq === crackProbeSeqRef.current) {
        setCrackStatus({
          hasAppliedCrack: Boolean(status?.hasAppliedCrack),
        });
      }
      if (status?.hasAppliedCrack) {
        setManageCrackTarget(target);
      } else {
        setCrackTarget(target);
      }
    } catch {
      // Probe failure must not block Apply Crack.
      setCrackTarget(target);
    }
  };

  useEffect(() => {
    const handlePointerDown = (event: MouseEvent) => {
      const target = event.target as Node | null;
      if (target && !searchPanelRef.current?.contains(target)) {
        setIsSearchOpen(false);
      }
    };

    document.addEventListener('mousedown', handlePointerDown);
    return () => document.removeEventListener('mousedown', handlePointerDown);
  }, []);

  // Antivirus exclusion prompt at the START of a new AetherDesk installation:
  // first launch after install/update, when the flag in settings.json is still
  // false, shows the modal once. Confirming persists the flag; dismissing via X
  // keeps it false so the prompt reappears on the next launch.
  const [showAntivirus, setShowAntivirus] = useState(false);

  useEffect(() => {
    invoke<boolean>('get_antivirus_exclusion_done')
      .then((done) => {
        if (!done) setShowAntivirus(true);
      })
      .catch(() => {
        // Never block the app if the settings read fails.
      });
  }, []);

  const filteredGames = useMemo(() => {
    return filterAndSortGames(allHomeGames, query);
  }, [allHomeGames, query]);

  useEffect(() => {
    setActiveResultIndex(null);
  }, [query]);

  useEffect(() => {
    if (activeResultIndex !== null && activeResultIndex >= filteredGames.length) {
      setActiveResultIndex(filteredGames.length > 0 ? filteredGames.length - 1 : null);
    }
  }, [activeResultIndex, filteredGames.length]);

  const hasSelectedGame = Boolean(selectedGame);
  const showManageCrack = Boolean(liveGame?.installed && crackStatus.hasAppliedCrack);

  const selectGame = (game: InstalledGame) => {
    setSelectedGame(game);
    setQuery(game.name);
    setIsSearchOpen(false);
    setActiveResultIndex(null);
  };

  const selectActiveResult = () => {
    const game =
      activeResultIndex !== null
        ? filteredGames[activeResultIndex]
        : filteredGames.length === 1
          ? filteredGames[0]
          : null;
    if (game) {
      selectGame(game);
    }
  };

  const openResource = async (site: HomeResource) => {
    if (!selectedGame) {
      toast.error('Select a Lua game first.');
      return;
    }

    try {
      await invoke('open_home_resource', {
        site,
        gameName: selectedGame.name,
      });
    } catch (err: unknown) {
      toast.error(`Failed to open external resource: ${toErrorMessage(err)}`);
    }
  };

  const executeSteamless = async (gameId: number) => {
    setIsSteamlessRunning(true);

    try {
      const result: SteamlessRunResult = await invoke('pick_and_run_steamless', {
        appId: gameId,
      });

      if (result.cancelled) {
        return;
      }

      toast.show(result.message, result.success ? 'success' : 'error');
    } catch (err: unknown) {
      const detail = toErrorMessage(err);
      toast.error(/^steamless\b/i.test(detail) ? detail : `Steamless failed: ${detail}`);
    } finally {
      setIsSteamlessRunning(false);
    }
  };

  const runSteamless = async () => {
    if (!liveGame) {
      toast.error('Select a Lua game first.');
      return;
    }

    if (!liveGame.installed || !liveGame.gamePath) {
      toast.error('Steamless requires the selected game to be installed locally.');
      return;
    }

    if (await checkGameRunning(liveGame.id, liveGame.name)) {
      return;
    }

    try {
      const toolStatus = await invoke<ExternalToolStatus>('get_external_tool_status', {
        toolId: 'steamless',
      });
      if (toolStatus.state !== 'ready') {
        setSteamlessInstallStatus(toolStatus);
        return;
      }
    } catch (err: unknown) {
      toast.error(`Failed to check Steamless status: ${toErrorMessage(err)}`);
      return;
    }

    await executeSteamless(liveGame.id);
  };

  return (
    <div className="home-view">
      <h1 className="home-title">HOME</h1>

      <div className="home-search-panel" ref={searchPanelRef}>
        <div className="home-search-wrapper">
          <input
            className="home-search-input"
            value={query}
            placeholder={isLoading ? 'Loading Lua games...' : 'Search games by name or App ID...'}
            disabled={isLoading}
            onFocus={() => setIsSearchOpen(true)}
            onChange={(event) => {
              setQuery(event.target.value);
              setSelectedGame(null);
              setIsSearchOpen(true);
              setActiveResultIndex(null);
            }}
            onKeyDown={(event) => {
              if (event.key === 'ArrowDown') {
                event.preventDefault();
                setIsSearchOpen(true);
                setActiveResultIndex((prev) => moveSuggestIndex(prev, filteredGames.length, 1));
              } else if (event.key === 'ArrowUp') {
                event.preventDefault();
                setIsSearchOpen(true);
                setActiveResultIndex((prev) => moveSuggestIndex(prev, filteredGames.length, -1));
              } else if (event.key === 'Enter' || event.key === 'Delete') {
                // Empty search (no text typed, no game selected): dismiss the
                // whole suggestion list instead of selecting a game.
                if (!query.trim() && !selectedGame) {
                  event.preventDefault();
                  setIsSearchOpen(false);
                } else if (event.key === 'Enter' && isSearchOpen && filteredGames.length > 0) {
                  event.preventDefault();
                  selectActiveResult();
                }
              } else if (event.key === 'Escape') {
                setIsSearchOpen(false);
              }
            }}
          />

          {query && (
            <button
              type="button"
              className="home-search-clear"
              aria-label="Clear search"
              onClick={() => {
                setQuery('');
                setSelectedGame(null);
                setIsSearchOpen(false);
                setActiveResultIndex(null);
              }}
            >
              &times;
            </button>
          )}

          <SearchSuggest
            open={isSearchOpen && !isLoading}
            items={filteredGames}
            emptyText="No Lua games found."
            activeIndex={activeResultIndex}
            maxVisible={MAX_VISIBLE_RESULTS}
            resetKey={query}
            onHoverIndex={setActiveResultIndex}
            onSelect={(item) => {
              const game = filteredGames.find((candidate) => candidate.id === item.id);
              if (game) selectGame(game);
            }}
          />
        </div>
      </div>

      <div className="home-action-grid">
        <button
          className="game-action-btn"
          onClick={() => {
            if (!hasSelectedGame) {
              toast.error('Select a Lua game first.');
              return;
            }
            setShowFindCrack(true);
          }}
        >
          Find Crack
        </button>
        <button
          className="game-action-btn"
          onClick={async () => {
            if (!selectedGame) {
              toast.error('Select a Lua game first.');
              return;
            }
            const target: CrackTargetGame = {
              name: selectedGame.name,
              appId: selectedGame.appId,
            };
            if (!liveGame?.installed) {
              toast.error('Apply Crack requires the selected game to be installed locally.');
              return;
            }
            if (await checkGameRunning(target.appId, target.name)) {
              return;
            }
            await beginCrackFlow(target);
          }}
        >
          {showManageCrack ? 'Manage Crack' : 'Apply Crack'}
        </button>
        <button
          className="game-action-btn"
          onClick={async () => {
            if (!selectedGame) {
              toast.error('Select a Lua game first.');
              return;
            }
            if (await checkGameRunning(selectedGame.id, selectedGame.name)) {
              return;
            }
            setShowAddDlc(true);
          }}
        >
          ADD DLCs
        </button>
        <button
          className="game-action-btn"
          disabled={isSteamlessRunning}
          onClick={runSteamless}
          title="Use Steamless for error 54, 86, or 6:0000065432. Search .exe in the top right and select the game .exe, prefer the one with Shipping in it if present."
        >
          {isSteamlessRunning ? 'Running...' : 'Steamless'}
        </button>
      </div>

      {showFindCrack && (
        <FindCrackModal
          onClose={() => setShowFindCrack(false)}
          onSelect={(site) => {
            setShowFindCrack(false);
            if (site === 'luatools') {
              const target = liveGame ?? selectedGame;
              if (target) {
                void openLuaToolsCrack(target);
              }
              return;
            }
            void openResource(site);
          }}
        />
      )}

      {luaToolsFixesModal && (
        <LuaToolsFixesModal
          appId={luaToolsFixesModal.appId}
          gameName={luaToolsFixesModal.gameName}
          fixes={luaToolsFixesModal.fixes}
          installed={Boolean(liveGame?.id === luaToolsFixesModal.appId && liveGame.installed)}
          hasAppliedCrack={liveGame?.id === luaToolsFixesModal.appId && crackStatus.hasAppliedCrack}
          onFixApplied={() => {
            void refreshCrackStatus(luaToolsFixesModal.appId);
          }}
          onClose={() => setLuaToolsFixesModal(null)}
        />
      )}

      {showAddDlc && selectedGame && (
        <AddDlcModal
          appId={(liveGame ?? selectedGame).id}
          gameName={(liveGame ?? selectedGame).name}
          onClose={() => setShowAddDlc(false)}
        />
      )}

      {showAntivirus && <AntivirusExclusionModal onDone={() => setShowAntivirus(false)} />}

      {manageCrackTarget && (
        <ManageCrackModal
          game={manageCrackTarget}
          onNewCrack={(cleanupMessage, warning) => {
            const target = manageCrackTarget;
            crackProbeSeqRef.current += 1;
            setManageCrackTarget(null);
            setCrackStatus(EMPTY_CRACK_STATUS);
            if (cleanupMessage) {
              toast.info(cleanupMessage);
            }
            if (warning) {
              setCrackRemovalWarning(warning);
            }
            setCrackTarget(target);
          }}
          onRemoved={(message, warning) => {
            crackProbeSeqRef.current += 1;
            setManageCrackTarget(null);
            setCrackStatus(EMPTY_CRACK_STATUS);
            toast.success(message);
            if (warning) {
              setCrackRemovalWarning(warning);
            }
          }}
          onCancel={() => setManageCrackTarget(null)}
        />
      )}

      {crackTarget && (
        <CrackModal
          game={crackTarget}
          onApplied={() => {
            if (liveGame?.installed) {
              void refreshCrackStatus(liveGame.id);
            }
          }}
          onClose={() => {
            setCrackTarget(null);
            if (liveGame?.installed) {
              void refreshCrackStatus(liveGame.id);
            }
          }}
        />
      )}

      {crackRemovalWarning && (
        <CleanupModal
          mode="warning"
          title="Crack files removed"
          text={crackRemovalWarning}
          onClose={() => setCrackRemovalWarning(null)}
        />
      )}

      {steamlessInstallStatus && (
        <ExternalToolInstallModal
          status={steamlessInstallStatus}
          onInstalled={() => setSteamlessInstallStatus(null)}
          onCancel={() => setSteamlessInstallStatus(null)}
        />
      )}
    </div>
  );
});
