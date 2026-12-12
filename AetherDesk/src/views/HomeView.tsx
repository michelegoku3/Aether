import { useEffect, useMemo, useRef, useState, memo } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { InstalledGame, useLibraryGames } from '../hooks/useLibraryGames';
import { CrackModal, CrackTargetGame } from '../modals/CrackModal';
import { AddDlcNoticeModal } from '../modals/FeatureNoticeModal';
import { FindCrackModal } from '../modals/FindCrackModal';
import { SavedCrackModal } from '../modals/SavedCrackModal';
import { AntivirusExclusionModal } from '../modals/AntivirusExclusionModal';
import { ExternalToolInstallModal } from '../modals/ExternalToolInstallModal';
import type { ExternalToolStatus } from '../types/externalTools';
import { SearchSuggest, moveSuggestIndex } from '../ui/SearchSuggest';
import { filterAndSortGames } from '../util/search';
import { toErrorMessage } from '../util/errors';
import { resolveLiveGame } from '../util/library';

const MAX_VISIBLE_RESULTS = 5;

type HomeResource = 'ofme' | 'gcw' | 'csrinru';

interface SteamlessRunResult {
  success: boolean;
  cancelled: boolean;
  message: string;
  exePath?: string;
  backupPath?: string;
  stdoutTail: string;
  stderrTail: string;
}

type HomeStatus = { text: string; type: 'info' | 'success' | 'error' };

export const HomeView = memo(function HomeView() {
  const { games, isLoading } = useLibraryGames();
  const [query, setQuery] = useState('');
  const [selectedGame, setSelectedGame] = useState<InstalledGame | null>(null);
  /**
   * Install state, read live: the search result is a snapshot taken when it was
   * picked, and the Library keeps scanning behind this view. A game Steam
   * finishes installing must become actionable without re-searching it.
   */
  const liveGame = resolveLiveGame(games, selectedGame);
  const [isSearchOpen, setIsSearchOpen] = useState(false);
  const [activeResultIndex, setActiveResultIndex] = useState<number | null>(null);
  const [status, setStatus] = useState<HomeStatus>({ text: '', type: 'info' });
  const [isSteamlessRunning, setIsSteamlessRunning] = useState(false);
  // Drop-zone Apply Crack modal target.
  const [crackTarget, setCrackTarget] = useState<CrackTargetGame | null>(null);
  // Saved-crack reuse prompt (backup/<appId>/crack already populated).
  const [savedCrackTarget, setSavedCrackTarget] = useState<CrackTargetGame | null>(null);
  const [showFindCrack, setShowFindCrack] = useState(false);
  const [steamlessInstallStatus, setSteamlessInstallStatus] = useState<ExternalToolStatus | null>(null);
  const [showAddDlcNotice, setShowAddDlcNotice] = useState(false);
  const searchPanelRef = useRef<HTMLDivElement | null>(null);

  /**
   * Entry point after antivirus gate: probe for a saved crack backup, then
   * either prompt to reuse it or open the normal drop-zone modal.
   */
  const beginCrackFlow = async (target: CrackTargetGame) => {
    // Mirror of the Steamless guard (and of the backend's own
    // `resolve_installed_game`): Apply Crack needs the game files on disk, so
    // the message names the requirement instead of failing deep in the
    // pipeline. A game Steam is still writing is not ready yet either.
    if (!liveGame?.installed) {
      setStatus({ text: 'Apply Crack requires the selected game to be installed locally.', type: 'error' });
      return;
    }
    try {
      const hasSaved: boolean = await invoke('has_saved_crack', {
        appId: Number(target.appId),
      });
      if (hasSaved) {
        setSavedCrackTarget(target);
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
    return filterAndSortGames(games, query);
  }, [games, query]);

  useEffect(() => {
    setActiveResultIndex(null);
  }, [query]);

  useEffect(() => {
    if (activeResultIndex !== null && activeResultIndex >= filteredGames.length) {
      setActiveResultIndex(filteredGames.length > 0 ? filteredGames.length - 1 : null);
    }
  }, [activeResultIndex, filteredGames.length]);

  const hasSelectedGame = Boolean(selectedGame);

  const selectGame = (game: InstalledGame) => {
    setSelectedGame(game);
    setQuery(game.name);
    setIsSearchOpen(false);
    setActiveResultIndex(null);
    setStatus({ text: '', type: 'info' });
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
      setStatus({ text: 'Select a Lua game first.', type: 'error' });
      return;
    }

    try {
      await invoke('open_home_resource', {
        site,
        gameName: selectedGame.name,
      });
      setStatus({ text: '', type: 'info' });
    } catch (err: unknown) {
      setStatus({ text: `Failed to open external resource: ${toErrorMessage(err)}`, type: 'error' });
    }
  };

  const executeSteamless = async (gameId: number) => {
    setIsSteamlessRunning(true);
    setStatus({ text: 'Select the game executable to run Steamless...', type: 'info' });

    try {
      const result: SteamlessRunResult = await invoke('pick_and_run_steamless', {
        appId: gameId,
      });

      if (result.cancelled) {
        setStatus({ text: '', type: 'info' });
        return;
      }

      setStatus({
        text: result.message,
        type: result.success ? 'success' : 'error',
      });
    } catch (err: unknown) {
      setStatus({ text: `Steamless failed: ${toErrorMessage(err)}`, type: 'error' });
    } finally {
      setIsSteamlessRunning(false);
    }
  };

  const runSteamless = async () => {
    if (!liveGame) {
      setStatus({ text: 'Select a Lua game first.', type: 'error' });
      return;
    }

    if (!liveGame.installed || !liveGame.gamePath) {
      setStatus({ text: 'Steamless requires the selected game to be installed locally.', type: 'error' });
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
      setStatus({ text: `Failed to check Steamless status: ${toErrorMessage(err)}`, type: 'error' });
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
            placeholder={isLoading ? 'Loading Lua games...' : 'Search a Lua game...'}
            disabled={isLoading}
            onFocus={() => setIsSearchOpen(true)}
            onChange={(event) => {
              setQuery(event.target.value);
              setSelectedGame(null);
              setIsSearchOpen(true);
              setActiveResultIndex(null);
              setStatus({ text: '', type: 'info' });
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
                setStatus({ text: '', type: 'info' });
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
          disabled={!hasSelectedGame}
          onClick={() => {
            if (!hasSelectedGame) {
              setStatus({ text: 'Select a Lua game first.', type: 'error' });
              return;
            }
            setShowFindCrack(true);
          }}
        >
          Find Crack
        </button>
        <button
          className="game-action-btn"
          disabled={!hasSelectedGame}
          onClick={async () => {
            if (!selectedGame) return;
            const target: CrackTargetGame = {
              name: selectedGame.name,
              appId: selectedGame.appId,
            };
            await beginCrackFlow(target);
          }}
        >
          Apply Crack
        </button>
        <button className="game-action-btn" disabled={!hasSelectedGame} onClick={() => setShowAddDlcNotice(true)}>
          ADD DLCs
        </button>
        <button
          className="game-action-btn"
          disabled={!hasSelectedGame || isSteamlessRunning}
          onClick={runSteamless}
          title="Use Steamless for error 54, 86, or 6:0000065432. Search .exe in the top right and select the game .exe, prefer the one with Shipping in it if present."
        >
          {isSteamlessRunning ? 'Running...' : 'Steamless'}
        </button>
      </div>

      {status.text && <div className={`home-status ${status.type}`}>{status.text}</div>}

      {showFindCrack && (
        <FindCrackModal
          onClose={() => setShowFindCrack(false)}
          onSelect={(site) => {
            setShowFindCrack(false);
            openResource(site);
          }}
        />
      )}

      {showAddDlcNotice && <AddDlcNoticeModal onClose={() => setShowAddDlcNotice(false)} />}

      {showAntivirus && <AntivirusExclusionModal onDone={() => setShowAntivirus(false)} />}

      {savedCrackTarget && (
        <SavedCrackModal
          game={savedCrackTarget}
          onReapplied={(message) => {
            setSavedCrackTarget(null);
            setStatus({ text: message, type: 'success' });
          }}
          onDeclined={(cleanupMessage) => {
            const target = savedCrackTarget;
            setSavedCrackTarget(null);
            if (cleanupMessage) {
              setStatus({ text: cleanupMessage, type: 'info' });
            }
            setCrackTarget(target);
          }}
          onCancel={() => setSavedCrackTarget(null)}
        />
      )}

      {crackTarget && <CrackModal game={crackTarget} onClose={() => setCrackTarget(null)} />}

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
