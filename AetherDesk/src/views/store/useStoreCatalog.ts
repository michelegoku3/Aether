import { useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { CACHE_CLEARED_EVENT } from '../../constants/library';
import { enrichDenuvoFlags } from '../../hooks/useDenuvoEnrichment';
import { useStoreSearch } from '../../hooks/useStoreSearch';
import { preloadGameCovers } from '../../ui/GameCover';
import { useTrendingStore } from './useTrendingStore';

const ITEMS_PER_PAGE = 20;
const MAX_LUATOOLS_PAGE_PROBES = ITEMS_PER_PAGE;
const LUATOOLS_ENRICH_DEBOUNCE_MS = 300;
const NON_DLC_STORE_KINDS = new Set(['game', 'demo', 'mod', 'rerelease']);

const isDlcStoreKind = (kind?: string) => {
  const normalized = kind?.trim().toLowerCase();
  return Boolean(normalized && !NON_DLC_STORE_KINDS.has(normalized));
};

interface Params {
  /** Hidden views stay mounted; only the visible tab may start network work. */
  active: boolean;
  settingsRevision: number;
  settingsReady: boolean;
}

export function useStoreCatalog({ active, settingsRevision, settingsReady }: Params) {
  const [page, setPage] = useState(1);
  const [luaToolsAvailability, setLuaToolsAvailability] = useState<Record<string, boolean>>({});
  const luaToolsAuthCache = useRef<{ revision: number; signedIn: boolean } | null>(null);
  const observedSettingsRevision = useRef<number | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const storeSearch = useStoreSearch();
  const trending = useTrendingStore(storeSearch.setResults);
  const { results, setResults, isLoading, hasSearched, activeQuery, error, search, clear } = storeSearch;
  const clearRef = useRef(clear);
  clearRef.current = clear;
  const trendingRef = useRef(trending);
  trendingRef.current = trending;

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void listen(CACHE_CLEARED_EVENT, () => {
      // "Clear caches" invalidated the backend's store cache. Drop what is on
      // screen; the active/query effect above decides when the next trending
      // preload is allowed to start, so a hidden Store tab does no network work.
      clearRef.current();
      trendingRef.current.reset();
      setLuaToolsAvailability({});
    })
      .then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      })
      .catch((error) => {
        console.warn('[store] cache-clear bridge unavailable:', error);
      });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (!active || !settingsReady || observedSettingsRevision.current === settingsRevision) return;
    observedSettingsRevision.current = settingsRevision;
    luaToolsAuthCache.current = null;
    setLuaToolsAvailability({});
    setPage(1);
    trending.reset();
    if (activeQuery.trim()) {
      // A failed refresh surfaces through the hook's error state.
      void search(activeQuery);
      return;
    }
    clear();
    // Refresh once per settings generation; search helpers intentionally keep
    // request ownership internally and need not retrigger this effect.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, settingsRevision, settingsReady]);

  const totalPages = Math.ceil(results.length / ITEMS_PER_PAGE) || 1;
  const startIndex = (page - 1) * ITEMS_PER_PAGE;
  const rawPageGames = results.slice(startIndex, startIndex + ITEMS_PER_PAGE);
  const pageKey = rawPageGames.map((game) => game.appId).join(',');
  const pageGames = useMemo(
    () =>
      rawPageGames.map((game) => {
        const flag = luaToolsAvailability[String(game.appId)];
        return flag === undefined ? game : { ...game, has_luatools_manifest: flag };
      }),
    [rawPageGames, luaToolsAvailability]
  );

  useEffect(() => {
    if (!active || rawPageGames.length === 0 || document.visibilityState !== 'visible') return;
    preloadGameCovers(
      rawPageGames.map((game) => ({ appId: game.appId, imageUrl: game.imageUrl })),
      rawPageGames.length
    );
    // pageKey represents the visible page identity.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, pageKey]);

  useEffect(() => {
    if (!active || !settingsReady || activeQuery.trim()) return;
    if (results.length < (page + 1) * ITEMS_PER_PAGE) {
      void trending.loadNext(ITEMS_PER_PAGE * 2);
    }
    // Session refs own offsets/in-flight requests; length/page are the top-up trigger.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, page, results.length, activeQuery, settingsReady]);

  useEffect(() => {
    scrollRef.current?.scrollTo({ top: 0 });
  }, [page, activeQuery]);

  useEffect(() => {
    if (!active || rawPageGames.length === 0 || !activeQuery.trim()) return;
    let cancelled = false;
    enrichDenuvoFlags(rawPageGames)
      .then((enriched) => {
        if (cancelled) return;
        const flags = new Map(enriched.map((game) => [String(game.appId), game.has_denuvo]));
        setResults((current) =>
          current.map((game) => {
            const flag = flags.get(String(game.appId));
            return flag === undefined ? game : { ...game, has_denuvo: flag };
          })
        );
      })
      .catch((error) => console.warn('Denuvo enrichment failed:', error));
    return () => {
      cancelled = true;
    };
    // pageKey is the complete enrichment request identity.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, pageKey]);

  useEffect(() => {
    if (!active || page !== 1 || rawPageGames.length === 0 || !activeQuery.trim()) return;
    const candidateIds: number[] = [];
    const seen = new Set<number>();
    for (const game of rawPageGames) {
      if (game.has_manifest || isDlcStoreKind(game.store_kind)) continue;
      const key = String(game.appId);
      if (luaToolsAvailability[key] !== undefined) continue;
      const numericId = Number(game.appId);
      if (!Number.isFinite(numericId) || numericId <= 0 || seen.has(numericId)) continue;
      seen.add(numericId);
      candidateIds.push(numericId);
      if (candidateIds.length >= MAX_LUATOOLS_PAGE_PROBES) break;
    }
    if (candidateIds.length === 0) return;

    let cancelled = false;
    const timer = setTimeout(() => {
      void (async () => {
        let signedIn: boolean;
        if (luaToolsAuthCache.current?.revision === settingsRevision) {
          signedIn = luaToolsAuthCache.current.signedIn;
        } else {
          try {
            const auth = await invoke<{ signedIn: boolean }>('get_luatools_auth_status');
            signedIn = Boolean(auth?.signedIn);
            luaToolsAuthCache.current = { revision: settingsRevision, signedIn };
          } catch {
            signedIn = false;
          }
        }
        if (cancelled || !signedIn) return;
        try {
          const map = await invoke<Record<string, boolean>>('check_luatools_availability_bulk', {
            appIds: candidateIds,
          });
          if (cancelled || !map || typeof map !== 'object') return;
          const entries = Object.entries(map).filter(([, value]) => typeof value === 'boolean');
          if (entries.length === 0) return;
          setLuaToolsAvailability((current) => {
            let changed = false;
            const next = { ...current };
            for (const [id, available] of entries) {
              if (next[id] !== available) {
                next[id] = available;
                changed = true;
              }
            }
            return changed ? next : current;
          });
        } catch {
          // Best-effort badge enrichment; never disrupts search results.
        }
      })();
    }, LUATOOLS_ENRICH_DEBOUNCE_MS);

    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
    // page + pageKey + activeQuery + settingsRevision define the enrichment scope.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, page, pageKey, activeQuery, settingsRevision]);

  const runSearch = async (query: string) => {
    setPage(1);
    if (!query.trim()) {
      clear();
      trending.reset();
      return;
    }
    await search(query);
  };

  const clearSearch = () => {
    clear();
    trending.reset();
  };

  return {
    scrollRef,
    page,
    setPage,
    pageGames,
    totalPages,
    isLoading,
    isTrendingLoading: trending.isLoading,
    hasSearched,
    activeQuery,
    searchError: error,
    runSearch,
    clearSearch,
  };
}
