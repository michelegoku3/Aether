import { describe, expect, it } from 'vitest';
import { dlcManagerReducer, filterDlcEntries, planApplyOutcomeFeedback, type DlcManagerState } from './useDlcManager';
import type { DlcCatalogEntry, GameDlcCatalogResponse } from '../types/dlc';

function makeEntry(overrides: Partial<DlcCatalogEntry> = {}): DlcCatalogEntry {
  return {
    appId: 2001,
    name: 'Shadow Expansion',
    imageUrl: '',
    kind: 'depot',
    status: 'missing',
    sizeBytes: 1024,
    depots: [],
    inLuaActive: false,
    inLuaDisabled: false,
    disabledInSteamAcf: false,
    ...overrides,
  };
}

function makeCatalog(dlcs: DlcCatalogEntry[]): GameDlcCatalogResponse {
  return {
    baseAppId: 1000,
    baseName: 'Base Game',
    hasLua: false,
    isDlcOnlyLua: true,
    installed: true,
    gamePath: 'C:/Steam/steamapps/common/Base',
    dlcs,
    unlockerStatus: {
      installedKind: 'none',
      gameDirExists: true,
      steamApi32Count: 0,
      steamApi64Count: 1,
      backupCount: 0,
      canInstall: true,
      cachedSmokeapi: false,
      cachedCreamapi: false,
    },
  };
}

describe('dlcManagerReducer', () => {
  it('ignores stale LOAD_SUCCESS and LOAD_ERROR responses', () => {
    let state: DlcManagerState = { phase: 'loading', appId: 1000, requestSeq: 2 };
    state = dlcManagerReducer(state, {
      type: 'LOAD_SUCCESS',
      requestSeq: 1,
      catalog: makeCatalog([makeEntry()]),
    });
    expect(state.phase).toBe('loading');

    state = dlcManagerReducer(state, {
      type: 'LOAD_ERROR',
      requestSeq: 1,
      message: 'stale timeout',
    });
    expect(state.phase).toBe('loading');

    state = dlcManagerReducer(state, {
      type: 'LOAD_SUCCESS',
      requestSeq: 2,
      catalog: makeCatalog([makeEntry()]),
    });
    expect(state.phase).toBe('ready');
  });

  it('toggles selection and filters entries by kind, status, and query', () => {
    const entries = [
      makeEntry({ appId: 2001, name: 'Alpha Pack', kind: 'entitlement', status: 'installed' }),
      makeEntry({ appId: 2002, name: 'Beta Expansion', kind: 'depot', status: 'missing' }),
      makeEntry({ appId: 2003, name: 'Gamma Skin', kind: 'entitlement', status: 'missing' }),
    ];

    let state: DlcManagerState = { phase: 'loading', appId: 1000, requestSeq: 1 };
    state = dlcManagerReducer(state, { type: 'LOAD_SUCCESS', requestSeq: 1, catalog: makeCatalog(entries) });
    state = dlcManagerReducer(state, { type: 'TOGGLE_SELECT', dlcId: 2002 });
    state = dlcManagerReducer(state, { type: 'TOGGLE_SELECT', dlcId: 2003 });
    expect(state.phase === 'ready' && state.selectedIds).toEqual([2002, 2003]);

    state = dlcManagerReducer(state, { type: 'TOGGLE_SELECT', dlcId: 2002 });
    expect(state.phase === 'ready' && state.selectedIds).toEqual([2003]);

    expect(filterDlcEntries(entries, '', 'unlocked').map((e) => e.appId)).toEqual([2001]);
    expect(filterDlcEntries(entries, '', 'locked').map((e) => e.appId)).toEqual([2002, 2003]);
    expect(filterDlcEntries(entries, '2003', 'all').map((e) => e.appId)).toEqual([2003]);
  });

  it('returns warning toast and keeps skipped DLCs selected when decryption keys are missing', () => {
    const partial = planApplyOutcomeFeedback(
      ['Added 16 DLC(s) (16 depot key(s)). Skipped 2 DLC(s) missing decryption keys (App IDs: 1340390, 4318640).'],
      [1340390, 4318640, 1340390]
    );
    expect(partial.toastKind).toBe('warning');
    expect(partial.nextSelectedIds).toEqual([1340390, 4318640]);

    const clean = planApplyOutcomeFeedback(['Added 16 DLC(s) (16 depot key(s)).'], []);
    expect(clean.toastKind).toBe('success');
    expect(clean.nextSelectedIds).toEqual([]);
  });

  it('prevents selecting unreleased DLCs and excludes them from locked/unlocked filters', () => {
    const entries = [
      makeEntry({ appId: 2001, name: 'Released DLC', status: 'missing' }),
      makeEntry({ appId: 1340390, name: 'project_caligula - test DLC', status: 'unreleased' }),
    ];

    let state: DlcManagerState = { phase: 'loading', appId: 529340, requestSeq: 1 };
    state = dlcManagerReducer(state, { type: 'LOAD_SUCCESS', requestSeq: 1, catalog: makeCatalog(entries) });
    state = dlcManagerReducer(state, { type: 'TOGGLE_SELECT', dlcId: 1340390 });
    expect(state.phase === 'ready' && state.selectedIds).toEqual([]);

    state = dlcManagerReducer(state, { type: 'SELECT_MANY', dlcIds: [2001, 1340390] });
    expect(state.phase === 'ready' && state.selectedIds).toEqual([2001]);

    expect(filterDlcEntries(entries, '', 'all').map((e) => e.appId)).toEqual([2001, 1340390]);
    expect(filterDlcEntries(entries, '', 'locked').map((e) => e.appId)).toEqual([2001]);
    expect(filterDlcEntries(entries, '', 'unlocked').map((e) => e.appId)).toEqual([]);
  });
});
