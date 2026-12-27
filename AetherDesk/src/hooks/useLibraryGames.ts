import {
  createContext,
  createElement,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { toast } from '../ui/toastStore';
import { CACHE_CLEARED_EVENT, LUA_LIBRARY_EVENT, type LuaLibraryChange } from '../constants/library';

/** Why one `setManifestid` line cannot be used (mirrors the Rust enum). */
export type ManifestGidProblem = 'notDecimalUint64' | 'malformedCall';

/**
 * One malformed `setManifestid` line found in a game's Lua.
 *
 * A single bad line makes AetherDLL reject the whole file, so the game
 * silently loses every depot override until it is repaired — which is why the
 * Library card is marked and the version editor has to stay openable.
 */
export interface LuaManifestIssue {
  /** 1-based line number in the Lua file, as Steam's own error reports it. */
  line: number;
  /** Depot id read from the call, when the call was readable. */
  depotId: number | null;
  /** Offending argument exactly as written in the file. */
  rawValue: string;
  problem: ManifestGidProblem;
  /**
   * True when the call is executed by the script engine, which is what makes
   * AetherDLL reject the whole file. An inactive (commented) issue is a trap
   * for the next "enable updates", not a broken load.
   */
  active: boolean;
}

export interface InstalledGame {
  id: number;
  name: string;
  appId: string;
  installDir: string;
  libraryPath: string;
  gamePath: string;
  installed: boolean;
  /**
   * Steam is still writing this game's content (`StateFlags` without "Fully
   * Installed"). Mutually exclusive with `installed`: the game is either
   * complete, in flight, or absent from Steam.
   */
  installing: boolean;
  imageUrl?: string;
  heroImageUrl?: string;
  /** Malformed pins of this game's Lua (empty/absent for a healthy file). */
  luaIssues?: LuaManifestIssue[];
}

type RefreshOrigin = 'initial' | 'manual' | 'automatic';

// Native Tauri events are the primary invalidation transport. This inexpensive
// atomic-revision read is only a recovery channel for WebView event loss; it
// never polls Steam, `stplug-in`, or any other filesystem path.
const REVISION_RECONCILIATION_INTERVAL_MS = 1_500;

/** Reused per-game backend answer, keyed by command + appId. */
interface GameStateCacheEntry {
  revision: number;
  promise: Promise<unknown>;
}

interface LibraryGamesContextValue {
  games: InstalledGame[];
  /** True only before the first completed Library scan. */
  isLoading: boolean;
  /** True while a later refresh preserves the last successful game list. */
  isRefreshing: boolean;
  /** Same canonical backend scan used by the Library Refresh button. */
  loadInstalledGames: () => void;
  /**
   * Single-flight cache for the per-game backend queries the Library cards and
   * modals issue (`get_lua_game_update_state`, `get_installed_lua_manifest_rows`,
   * `get_game_builds`, `get_saved_builds`, …).
   *
   * Concurrent callers share one in-flight Promise, and a completed answer is
   * reused until the library data is refreshed (every successful scan bumps
   * the revision and clears the cache, and `library://lua-changed` triggers
   * that scan), so nothing can go stale behind the user's back.
   */
  queryGameState: <T>(appId: number, command: string, args?: Record<string, unknown>) => Promise<T>;
  /** Drops cached answers for one app (or all, when omitted). */
  invalidateGameState: (appId?: number) => void;
}

const LibraryGamesContext = createContext<LibraryGamesContextValue | null>(null);

/**
 * Single source of truth for Lua library data across Library and Home.
 *
 * The provider subscribes before starting its initial scan, serializes all
 * refreshes, and coalesces any invalidations received while a scan is running.
 * The backend event is only an invalidation signal: every refresh calls
 * `get_installed_library_games`, exactly like the visible Refresh control.
 */
export const LibraryGamesProvider = ({ children }: { children: ReactNode }) => {
  const [games, setGames] = useState<InstalledGame[]>([]);
  const [isLoading, setIsLoading] = useState(true);
  const [isRefreshing, setIsRefreshing] = useState(false);

  const mountedRef = useRef(true);
  const hasCompletedInitialScanRef = useRef(false);
  const warmedLibraryRef = useRef(false);
  const loadingRef = useRef(false);
  const pendingRef = useRef<RefreshOrigin | null>(null);
  const requestRevisionRef = useRef(0);
  const lastObservedLibraryRevisionRef = useRef<number | null>(null);
  // Per-game query cache (see `queryGameState`). `gameStateRevisionRef` is
  // bumped every time a scan commits new data, which is exactly the moment any
  // cached Lua-derived answer may have become wrong.
  const gameStateCacheRef = useRef<Map<string, GameStateCacheEntry>>(new Map());
  const gameStateRevisionRef = useRef(0);

  const invalidateGameState = useCallback((appId?: number) => {
    const cache = gameStateCacheRef.current;
    if (appId === undefined) {
      cache.clear();
      return;
    }
    const suffix = `:${appId}`;
    for (const key of Array.from(cache.keys())) {
      if (key.endsWith(suffix)) cache.delete(key);
    }
  }, []);

  const queryGameState = useCallback(
    <T>(appId: number, command: string, args: Record<string, unknown> = {}): Promise<T> => {
      const serializedArgs =
        Object.keys(args).length === 0
          ? ''
          : JSON.stringify(
              Object.keys(args)
                .sort()
                .reduce<Record<string, unknown>>((acc, k) => {
                  acc[k] = args[k];
                  return acc;
                }, {})
            );
      const key = `${command}:${serializedArgs}:${appId}`;
      const cache = gameStateCacheRef.current;
      const cached = cache.get(key);
      if (cached && cached.revision === gameStateRevisionRef.current) {
        return cached.promise as Promise<T>;
      }
      const promise = invoke<T>(command, { appId, ...args }).catch((error: unknown) => {
        // A failure must never be cached: the next caller has to retry.
        if (cache.get(key)?.promise === promise) cache.delete(key);
        throw error;
      });
      cache.set(key, { revision: gameStateRevisionRef.current, promise });
      return promise;
    },
    []
  );

  const scheduleRefresh = useCallback((origin: RefreshOrigin) => {
    if (loadingRef.current) {
      // Manual refresh has the strongest intent, but every origin resolves to
      // one canonical follow-up scan once the in-flight result is committed.
      if (origin === 'manual' || pendingRef.current === null) {
        pendingRef.current = origin;
      }
      return;
    }

    loadingRef.current = true;
    const requestRevision = ++requestRevisionRef.current;
    const isInitial = !hasCompletedInitialScanRef.current;
    if (mountedRef.current) {
      if (isInitial) {
        setIsLoading(true);
      } else {
        setIsRefreshing(true);
      }
    }

    void invoke<InstalledGame[]>('get_installed_library_games')
      .then((result) => {
        if (!mountedRef.current || requestRevision !== requestRevisionRef.current) return;
        const nextGames = result || [];
        setGames(nextGames);
        // New library data invalidates every cached per-game answer.
        gameStateRevisionRef.current += 1;
        gameStateCacheRef.current.clear();
        hasCompletedInitialScanRef.current = true;
        // Warm names and store metadata once, after the scan that already
        // enumerates the library: the command receives those App IDs instead
        // of walking every ACF again at startup.
        if (!warmedLibraryRef.current && nextGames.length > 0) {
          warmedLibraryRef.current = true;
          const appIds = nextGames
            .map((game) => Number(game.appId))
            .filter((appId) => Number.isFinite(appId) && appId > 0);
          if (appIds.length > 0) {
            void invoke<number>('warm_library_game_cache', { appIds }).catch((error: unknown) => {
              console.warn('Library cache warm-up failed:', error);
            });
          }
        }
      })
      .catch((error: unknown) => {
        if (!mountedRef.current || requestRevision !== requestRevisionRef.current) return;
        const message = `Failed to scan Steam library: ${String(error)}`;
        if (origin === 'manual' || !hasCompletedInitialScanRef.current) {
          toast.error(message, { replaceKey: 'library-scan' });
        } else {
          // Keep the last valid list fully usable after a background error.
          console.warn('[library] background refresh failed:', error);
        }
      })
      .finally(() => {
        loadingRef.current = false;
        if (mountedRef.current && requestRevision === requestRevisionRef.current) {
          setIsLoading(false);
          setIsRefreshing(false);
        }

        const pendingOrigin = pendingRef.current;
        pendingRef.current = null;
        if (pendingOrigin && mountedRef.current) {
          scheduleRefresh(pendingOrigin);
        }
      });
  }, []);

  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    let reconciliationTimer: number | undefined;
    let cancelled = false;

    const acceptRevision = (revision: number | undefined): boolean => {
      if (typeof revision !== 'number' || !Number.isFinite(revision)) {
        // A malformed legacy event is still an invalidation: do not make a
        // recoverable payload issue leave the visible Library stale.
        return true;
      }
      const previous = lastObservedLibraryRevisionRef.current;
      if (previous !== null && revision <= previous) return false;
      lastObservedLibraryRevisionRef.current = revision;
      return true;
    };

    const reconcileRevision = async () => {
      try {
        const revision = await invoke<number>('get_library_change_revision');
        if (cancelled) return;

        const previous = lastObservedLibraryRevisionRef.current;
        if (previous === null) {
          // The first baseline is covered by the initial complete scan below.
          lastObservedLibraryRevisionRef.current = revision;
          return;
        }
        if (revision > previous) {
          lastObservedLibraryRevisionRef.current = revision;
          console.warn('[library] recovered a missed change event at revision', revision);
          scheduleRefresh('automatic');
        }
      } catch (error) {
        // The pushed event path remains available if this optional safety net
        // cannot be called (for example during application shutdown).
        console.warn('[library] revision reconciliation unavailable:', error);
      }
    };

    const onVisibilityChange = () => {
      if (document.visibilityState === 'visible') {
        void reconcileRevision();
      }
    };

    const subscribeThenLoad = async () => {
      try {
        unlisten = await listen<LuaLibraryChange>(LUA_LIBRARY_EVENT, (event) => {
          if (acceptRevision(event.payload?.revision)) {
            scheduleRefresh('automatic');
          }
        });
      } catch (error) {
        // A manual Refresh and the revision safety net remain valid if the
        // event bridge is unavailable. Do not leave the Library stale.
        console.warn('[library] event bridge unavailable:', error);
      }

      if (cancelled) {
        unlisten?.();
        return;
      }

      // Subscribe first, then establish the revision baseline and scan. A
      // change before the baseline is included by the following full scan; a
      // change after it is either pushed or recovered by the next heartbeat.
      await reconcileRevision();
      if (cancelled) return;
      scheduleRefresh('initial');

      reconciliationTimer = window.setInterval(() => {
        if (document.visibilityState === 'visible') {
          void reconcileRevision();
        }
      }, REVISION_RECONCILIATION_INTERVAL_MS);
      document.addEventListener('visibilitychange', onVisibilityChange);
    };

    void subscribeThenLoad();
    return () => {
      cancelled = true;
      if (reconciliationTimer !== undefined) {
        window.clearInterval(reconciliationTimer);
      }
      document.removeEventListener('visibilitychange', onVisibilityChange);
      unlisten?.();
    };
  }, [scheduleRefresh]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    let unlisten: UnlistenFn | undefined;
    let cancelled = false;
    void listen(CACHE_CLEARED_EVENT, () => {
      // The backend dropped its caches; the per-game promise cache and the
      // library snapshot are the two places this hook could still serve stale
      // data. One full scan re-establishes both.
      invalidateGameState();
      scheduleRefresh('manual');
    })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch((error) => {
        console.warn('[library] cache-clear bridge unavailable:', error);
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [invalidateGameState, scheduleRefresh]);

  const loadInstalledGames = useCallback(() => scheduleRefresh('manual'), [scheduleRefresh]);

  const value = useMemo<LibraryGamesContextValue>(
    () => ({
      games,
      isLoading,
      isRefreshing,
      loadInstalledGames,
      queryGameState,
      invalidateGameState,
    }),
    [games, invalidateGameState, isLoading, isRefreshing, loadInstalledGames, queryGameState]
  );

  return createElement(LibraryGamesContext.Provider, { value }, children);
};

export const useLibraryGames = (): LibraryGamesContextValue => {
  const context = useContext(LibraryGamesContext);
  if (!context) {
    throw new Error('useLibraryGames must be used inside LibraryGamesProvider');
  }
  return context;
};
