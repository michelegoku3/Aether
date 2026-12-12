import { useCallback, useEffect, useMemo, useReducer, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type {
  DlcApplyMode,
  DlcApplyOutcome,
  DlcBundleSource,
  DlcCatalogEntry,
  DlcMutationOutcome,
  DlcUnlockerKind,
  DlcUnlockerOutcome,
  GameDlcCatalogResponse,
  LuaToolsDlcInfo,
} from '../types/dlc';
import { toErrorMessage } from '../util/errors';

export type DlcModalTab = 'lua' | 'unlocker';
export type DlcFilter = 'all' | 'missing' | 'active' | 'depot' | 'entitlement';

export type DlcBusyAction =
  | { kind: 'idle' }
  | { kind: 'applyingLua'; label: string }
  | { kind: 'togglingDlc'; dlcId: number }
  | { kind: 'removingDlc'; dlcId: number }
  | { kind: 'probingLuaTools'; dlcId: number }
  | { kind: 'installingUnlocker'; unlocker: DlcUnlockerKind }
  | { kind: 'uninstallingUnlocker' };

export type DlcManagerState =
  | {
      phase: 'loading';
      appId: number;
      requestSeq: number;
    }
  | {
      phase: 'error';
      appId: number;
      requestSeq: number;
      message: string;
    }
  | {
      phase: 'ready';
      appId: number;
      requestSeq: number;
      catalog: GameDlcCatalogResponse;
      tab: DlcModalTab;
      search: string;
      filter: DlcFilter;
      selectedIds: number[];
      busy: DlcBusyAction;
      probedLuaTools: Record<number, LuaToolsDlcInfo>;
      lastNotice: { kind: 'success' | 'error' | 'info'; text: string } | null;
    };

export type DlcManagerEvent =
  | { type: 'LOAD_START'; appId: number; requestSeq: number }
  | { type: 'LOAD_SUCCESS'; requestSeq: number; catalog: GameDlcCatalogResponse }
  | { type: 'LOAD_ERROR'; requestSeq: number; message: string }
  | { type: 'SET_TAB'; tab: DlcModalTab }
  | { type: 'SET_SEARCH'; search: string }
  | { type: 'SET_FILTER'; filter: DlcFilter }
  | { type: 'TOGGLE_SELECT'; dlcId: number }
  | { type: 'SELECT_MANY'; dlcIds: number[] }
  | { type: 'CLEAR_SELECTION' }
  | { type: 'SET_BUSY'; busy: DlcBusyAction }
  | { type: 'RECORD_PROBE'; dlcId: number; info: LuaToolsDlcInfo }
  | { type: 'SET_NOTICE'; notice: { kind: 'success' | 'error' | 'info'; text: string } | null };

export function dlcManagerReducer(state: DlcManagerState, event: DlcManagerEvent): DlcManagerState {
  switch (event.type) {
    case 'LOAD_START':
      return {
        phase: 'loading',
        appId: event.appId,
        requestSeq: event.requestSeq,
      };
    case 'LOAD_SUCCESS': {
      // Stale-reply guard: ignore responses from superseded fetches.
      if (event.requestSeq !== state.requestSeq) {
        return state;
      }
      const prevTab = state.phase === 'ready' ? state.tab : 'lua';
      const prevSearch = state.phase === 'ready' ? state.search : '';
      const prevFilter = state.phase === 'ready' ? state.filter : 'all';
      const prevProbes = state.phase === 'ready' && state.appId === event.catalog.baseAppId ? state.probedLuaTools : {};
      const prevNotice = state.phase === 'ready' && state.appId === event.catalog.baseAppId ? state.lastNotice : null;
      const validIds = new Set(event.catalog.dlcs.map((d) => d.appId));
      const keptSelection =
        state.phase === 'ready' && state.appId === event.catalog.baseAppId
          ? state.selectedIds.filter((id) => validIds.has(id))
          : [];
      return {
        phase: 'ready',
        appId: event.catalog.baseAppId,
        requestSeq: event.requestSeq,
        catalog: event.catalog,
        tab: prevTab,
        search: prevSearch,
        filter: prevFilter,
        selectedIds: keptSelection,
        busy: { kind: 'idle' },
        probedLuaTools: prevProbes,
        lastNotice: prevNotice,
      };
    }
    case 'LOAD_ERROR':
      if (event.requestSeq !== state.requestSeq) {
        return state;
      }
      return {
        phase: 'error',
        appId: state.appId,
        requestSeq: event.requestSeq,
        message: event.message,
      };
    case 'SET_TAB':
      return state.phase === 'ready' ? { ...state, tab: event.tab } : state;
    case 'SET_SEARCH':
      return state.phase === 'ready' ? { ...state, search: event.search } : state;
    case 'SET_FILTER':
      return state.phase === 'ready' ? { ...state, filter: event.filter } : state;
    case 'TOGGLE_SELECT': {
      if (state.phase !== 'ready') return state;
      const exists = state.selectedIds.includes(event.dlcId);
      const selectedIds = exists
        ? state.selectedIds.filter((id) => id !== event.dlcId)
        : [...state.selectedIds, event.dlcId];
      return { ...state, selectedIds };
    }
    case 'SELECT_MANY':
      return state.phase === 'ready' ? { ...state, selectedIds: Array.from(new Set(event.dlcIds)) } : state;
    case 'CLEAR_SELECTION':
      return state.phase === 'ready' ? { ...state, selectedIds: [] } : state;
    case 'SET_BUSY':
      return state.phase === 'ready' ? { ...state, busy: event.busy } : state;
    case 'RECORD_PROBE':
      return state.phase === 'ready'
        ? {
            ...state,
            busy: { kind: 'idle' },
            probedLuaTools: { ...state.probedLuaTools, [event.dlcId]: event.info },
          }
        : state;
    case 'SET_NOTICE':
      return state.phase === 'ready' ? { ...state, lastNotice: event.notice } : state;
  }
}

export function filterDlcEntries(entries: DlcCatalogEntry[], search: string, filter: DlcFilter): DlcCatalogEntry[] {
  const q = search.trim().toLowerCase();
  return entries.filter((entry) => {
    if (filter === 'missing' && entry.status !== 'missing' && entry.status !== 'needsManifest') {
      return false;
    }
    if (filter === 'active' && entry.status !== 'installed' && entry.status !== 'added') {
      return false;
    }
    if (filter === 'depot' && entry.kind !== 'depot') {
      return false;
    }
    if (filter === 'entitlement' && entry.kind !== 'entitlement') {
      return false;
    }
    if (!q) return true;
    return entry.name.toLowerCase().includes(q) || String(entry.appId).includes(q);
  });
}

export function useDlcManager(appId: number) {
  const seqRef = useRef(0);
  const [state, dispatch] = useReducer(dlcManagerReducer, {
    phase: 'loading',
    appId,
    requestSeq: 0,
  });

  const loadCatalog = useCallback(
    async (forceRefresh = false) => {
      const nextSeq = ++seqRef.current;
      dispatch({ type: 'LOAD_START', appId, requestSeq: nextSeq });
      try {
        const catalog = await invoke<GameDlcCatalogResponse>('get_game_dlcs', {
          appId,
          forceRefresh,
        });
        dispatch({ type: 'LOAD_SUCCESS', requestSeq: nextSeq, catalog });
      } catch (err: unknown) {
        dispatch({ type: 'LOAD_ERROR', requestSeq: nextSeq, message: toErrorMessage(err) });
      }
    },
    [appId]
  );

  useEffect(() => {
    void loadCatalog(false);
  }, [loadCatalog]);

  const reloadInPlace = useCallback(async () => {
    const seq = seqRef.current;
    try {
      const catalog = await invoke<GameDlcCatalogResponse>('get_game_dlcs', {
        appId,
        forceRefresh: false,
      });
      dispatch({ type: 'LOAD_SUCCESS', requestSeq: seq, catalog });
    } catch {
      // Keep current ready view if silent refresh fails.
    }
  }, [appId]);

  const applyLuaDlcs = useCallback(
    async (dlcIds: number[], mode: DlcApplyMode, source?: DlcBundleSource) => {
      const label =
        mode === 'entitlement'
          ? 'Adding entitlement DLC(s)...'
          : mode === 'luaToolsSingle'
            ? 'Downloading DLC via LuaTools...'
            : `Extracting DLC(s) from ${source ?? 'bundle'}...`;
      dispatch({ type: 'SET_BUSY', busy: { kind: 'applyingLua', label } });
      try {
        const outcome = await invoke<DlcApplyOutcome>('apply_lua_dlcs', {
          appId,
          dlcIds,
          mode,
          source: source ?? null,
        });
        await reloadInPlace();
        dispatch({ type: 'CLEAR_SELECTION' });
        dispatch({ type: 'SET_NOTICE', notice: { kind: 'success', text: outcome.message } });
        return outcome;
      } catch (err: unknown) {
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        dispatch({ type: 'SET_NOTICE', notice: { kind: 'error', text: toErrorMessage(err) } });
        throw err;
      }
    },
    [appId, reloadInPlace]
  );

  const toggleLuaDlc = useCallback(
    async (dlcId: number, enabled: boolean) => {
      dispatch({ type: 'SET_BUSY', busy: { kind: 'togglingDlc', dlcId } });
      try {
        const outcome = await invoke<DlcMutationOutcome>('toggle_lua_dlc', {
          appId,
          dlcId,
          enabled,
        });
        await reloadInPlace();
        dispatch({ type: 'SET_NOTICE', notice: { kind: 'success', text: outcome.message } });
        return outcome;
      } catch (err: unknown) {
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        dispatch({ type: 'SET_NOTICE', notice: { kind: 'error', text: toErrorMessage(err) } });
        throw err;
      }
    },
    [appId, reloadInPlace]
  );

  const removeLuaDlc = useCallback(
    async (dlcId: number) => {
      dispatch({ type: 'SET_BUSY', busy: { kind: 'removingDlc', dlcId } });
      try {
        const outcome = await invoke<DlcMutationOutcome>('remove_lua_dlc', {
          appId,
          dlcId,
        });
        await reloadInPlace();
        dispatch({ type: 'SET_NOTICE', notice: { kind: 'success', text: outcome.message } });
        return outcome;
      } catch (err: unknown) {
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        dispatch({ type: 'SET_NOTICE', notice: { kind: 'error', text: toErrorMessage(err) } });
        throw err;
      }
    },
    [appId, reloadInPlace]
  );

  const probeLuaToolsDlc = useCallback(
    async (dlcId: number) => {
      dispatch({ type: 'SET_BUSY', busy: { kind: 'probingLuaTools', dlcId } });
      try {
        const info = await invoke<LuaToolsDlcInfo>('probe_luatools_dlc', {
          appId,
          dlcId,
        });
        dispatch({ type: 'RECORD_PROBE', dlcId, info });
        return info;
      } catch (err: unknown) {
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        dispatch({ type: 'SET_NOTICE', notice: { kind: 'error', text: toErrorMessage(err) } });
        throw err;
      }
    },
    [appId]
  );

  const installUnlocker = useCallback(
    async (kind: DlcUnlockerKind, dlcIds: number[], unlockAll: boolean) => {
      dispatch({ type: 'SET_BUSY', busy: { kind: 'installingUnlocker', unlocker: kind } });
      try {
        const outcome = await invoke<DlcUnlockerOutcome>('install_dlc_unlocker', {
          appId,
          kind,
          dlcIds,
          unlockAll,
        });
        await reloadInPlace();
        dispatch({ type: 'SET_NOTICE', notice: { kind: 'success', text: outcome.message } });
        return outcome;
      } catch (err: unknown) {
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        dispatch({ type: 'SET_NOTICE', notice: { kind: 'error', text: toErrorMessage(err) } });
        throw err;
      }
    },
    [appId, reloadInPlace]
  );

  const uninstallUnlocker = useCallback(async () => {
    dispatch({ type: 'SET_BUSY', busy: { kind: 'uninstallingUnlocker' } });
    try {
      const outcome = await invoke<DlcUnlockerOutcome>('uninstall_dlc_unlocker', {
        appId,
      });
      await reloadInPlace();
      dispatch({ type: 'SET_NOTICE', notice: { kind: 'success', text: outcome.message } });
      return outcome;
    } catch (err: unknown) {
      dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
      dispatch({ type: 'SET_NOTICE', notice: { kind: 'error', text: toErrorMessage(err) } });
      throw err;
    }
  }, [appId, reloadInPlace]);

  const filteredDlcs = useMemo(() => {
    if (state.phase !== 'ready') return [];
    return filterDlcEntries(state.catalog.dlcs, state.search, state.filter);
  }, [state]);

  return {
    state,
    filteredDlcs,
    dispatch,
    loadCatalog,
    applyLuaDlcs,
    toggleLuaDlc,
    removeLuaDlc,
    probeLuaToolsDlc,
    installUnlocker,
    uninstallUnlocker,
  };
}
