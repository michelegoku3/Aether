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
import { toast } from '../ui/toastStore';
import { toErrorMessage } from '../util/errors';

export type DlcModalTab = 'lua' | 'unlocker';
export type DlcFilter = 'all' | 'unlocked' | 'locked';

export type DlcBusyAction =
  | { kind: 'idle' }
  | { kind: 'applyingLua'; label: string }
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
  | { type: 'RECORD_PROBE'; dlcId: number; info: LuaToolsDlcInfo };

export function isDlcSelectable(entry: DlcCatalogEntry): boolean {
  return entry.status !== 'unreleased';
}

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
      const validIds = new Set(event.catalog.dlcs.filter(isDlcSelectable).map((d) => d.appId));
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
      const target = state.catalog.dlcs.find((d) => d.appId === event.dlcId);
      if (target && !isDlcSelectable(target)) {
        return state;
      }
      const exists = state.selectedIds.includes(event.dlcId);
      const selectedIds = exists
        ? state.selectedIds.filter((id) => id !== event.dlcId)
        : [...state.selectedIds, event.dlcId];
      return { ...state, selectedIds };
    }
    case 'SELECT_MANY': {
      if (state.phase !== 'ready') return state;
      const selectableIds = new Set(state.catalog.dlcs.filter(isDlcSelectable).map((d) => d.appId));
      return { ...state, selectedIds: Array.from(new Set(event.dlcIds.filter((id) => selectableIds.has(id)))) };
    }
    case 'CLEAR_SELECTION':
      return state.phase === 'ready' ? { ...state, selectedIds: [] } : state;
    case 'SET_BUSY':
      return state.phase === 'ready' ? { ...state, busy: event.busy } : state;
    case 'RECORD_PROBE':
      return state.phase === 'ready'
        ? {
            ...state,
            probedLuaTools: { ...state.probedLuaTools, [event.dlcId]: event.info },
          }
        : state;
  }
}

export interface ApplyOutcomeFeedback {
  toastKind: 'success' | 'warning';
  message: string;
  nextSelectedIds: number[];
}

export function planApplyOutcomeFeedback(messages: string[], missingKeysDlcs: number[]): ApplyOutcomeFeedback {
  const uniqueMissing = Array.from(new Set(missingKeysDlcs));
  return {
    toastKind: uniqueMissing.length > 0 ? 'warning' : 'success',
    message: messages.join(' '),
    nextSelectedIds: uniqueMissing,
  };
}

export function filterDlcEntries(entries: DlcCatalogEntry[], search: string, filter: DlcFilter): DlcCatalogEntry[] {
  const q = search.trim().toLowerCase();
  return entries.filter((entry) => {
    const isUnlocked = entry.status === 'installed' || entry.status === 'added';
    if (filter === 'unlocked' && !isUnlocked) {
      return false;
    }
    if (filter === 'locked' && (isUnlocked || entry.status === 'unreleased')) {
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

  const applySelectedDlcs = useCallback(
    async (opts: {
      reenableIds?: number[];
      entitlementIds?: number[];
      depotIds?: number[];
      depotMode?: Exclude<DlcApplyMode, 'entitlement'>;
      depotSource?: DlcBundleSource;
    }) => {
      const reenableIds = opts.reenableIds ?? [];
      const entitlementIds = opts.entitlementIds ?? [];
      const depotIds = opts.depotIds ?? [];
      if (reenableIds.length === 0 && entitlementIds.length === 0 && depotIds.length === 0) {
        return;
      }

      const label =
        depotIds.length > 0
          ? opts.depotMode === 'luaToolsSingle'
            ? 'Downloading depot DLC(s) via LuaTools...'
            : `Fetching depot DLC(s) from ${opts.depotSource ?? 'bundle'}...`
          : entitlementIds.length > 0
            ? 'Adding selected DLC(s)...'
            : 'Enabling selected DLC(s)...';

      dispatch({ type: 'SET_BUSY', busy: { kind: 'applyingLua', label } });
      const messages: string[] = [];
      const missingKeysDlcs: number[] = [];
      try {
        for (const dlcId of reenableIds) {
          const outcome = await invoke<DlcMutationOutcome>('toggle_lua_dlc', {
            appId,
            dlcId,
            enabled: true,
          });
          if (reenableIds.length === 1) {
            messages.push(outcome.message);
          }
        }
        if (reenableIds.length > 1) {
          messages.push(`Re-enabled ${reenableIds.length} DLC(s).`);
        }

        if (entitlementIds.length > 0) {
          const outcome = await invoke<DlcApplyOutcome>('apply_lua_dlcs', {
            appId,
            dlcIds: entitlementIds,
            mode: 'entitlement',
            source: null,
          });
          messages.push(outcome.message);
          missingKeysDlcs.push(...outcome.missingKeysDlcs);
        }

        if (depotIds.length > 0) {
          const mode = opts.depotMode ?? 'luaToolsSingle';
          const outcome = await invoke<DlcApplyOutcome>('apply_lua_dlcs', {
            appId,
            dlcIds: depotIds,
            mode,
            source: mode === 'bundleExtract' ? (opts.depotSource ?? null) : null,
          });
          messages.push(outcome.message);
          missingKeysDlcs.push(...outcome.missingKeysDlcs);
        }

        await reloadInPlace();
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        const feedback = planApplyOutcomeFeedback(messages, missingKeysDlcs);
        if (feedback.nextSelectedIds.length > 0) {
          dispatch({ type: 'SELECT_MANY', dlcIds: feedback.nextSelectedIds });
        } else {
          dispatch({ type: 'CLEAR_SELECTION' });
        }
        if (feedback.toastKind === 'warning') {
          toast.warning(feedback.message);
        } else {
          toast.success(feedback.message);
        }
      } catch (err: unknown) {
        await reloadInPlace();
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        toast.error(toErrorMessage(err));
        throw err;
      }
    },
    [appId, reloadInPlace]
  );

  const disableLuaDlcs = useCallback(
    async (dlcIds: number[]) => {
      if (dlcIds.length === 0) return;
      dispatch({ type: 'SET_BUSY', busy: { kind: 'applyingLua', label: 'Disabling selected DLC(s)...' } });
      try {
        let lastMessage = '';
        for (const dlcId of dlcIds) {
          const outcome = await invoke<DlcMutationOutcome>('toggle_lua_dlc', {
            appId,
            dlcId,
            enabled: false,
          });
          lastMessage = outcome.message;
        }
        await reloadInPlace();
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        dispatch({ type: 'CLEAR_SELECTION' });
        toast.success(dlcIds.length === 1 ? lastMessage : `Disabled ${dlcIds.length} DLC(s).`);
      } catch (err: unknown) {
        await reloadInPlace();
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        toast.error(toErrorMessage(err));
        throw err;
      }
    },
    [appId, reloadInPlace]
  );

  const removeLuaDlcs = useCallback(
    async (dlcIds: number[]) => {
      if (dlcIds.length === 0) return;
      dispatch({ type: 'SET_BUSY', busy: { kind: 'applyingLua', label: 'Removing selected DLC(s)...' } });
      try {
        let lastMessage = '';
        for (const dlcId of dlcIds) {
          const outcome = await invoke<DlcMutationOutcome>('remove_lua_dlc', {
            appId,
            dlcId,
          });
          lastMessage = outcome.message;
        }
        await reloadInPlace();
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        dispatch({ type: 'CLEAR_SELECTION' });
        toast.success(dlcIds.length === 1 ? lastMessage : `Removed ${dlcIds.length} DLC(s).`);
      } catch (err: unknown) {
        await reloadInPlace();
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
        toast.error(toErrorMessage(err));
        throw err;
      }
    },
    [appId, reloadInPlace]
  );

  const probeLuaToolsDlcs = useCallback(
    async (dlcIds: number[]) => {
      await Promise.all(
        dlcIds.map(async (dlcId) => {
          try {
            const info = await invoke<LuaToolsDlcInfo>('probe_luatools_dlc', {
              appId,
              dlcId,
            });
            dispatch({ type: 'RECORD_PROBE', dlcId, info });
          } catch {
            // Silent probe failure: user can still choose any source manually.
          }
        })
      );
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
        toast.success(outcome.message);
        return outcome;
      } catch (err: unknown) {
        toast.error(toErrorMessage(err));
        throw err;
      } finally {
        dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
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
      toast.success(outcome.message);
      return outcome;
    } catch (err: unknown) {
      toast.error(toErrorMessage(err));
      throw err;
    } finally {
      dispatch({ type: 'SET_BUSY', busy: { kind: 'idle' } });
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
    applySelectedDlcs,
    disableLuaDlcs,
    removeLuaDlcs,
    probeLuaToolsDlcs,
    installUnlocker,
    uninstallUnlocker,
  };
}
