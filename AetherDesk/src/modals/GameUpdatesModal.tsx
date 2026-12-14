import { useCallback, useEffect, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { buildHeroUrls } from '../ui/GameHeroImage';
import { ModalShell } from '../ui/ModalShell';
import { RefreshIcon } from '../ui/icons';
import { StatusType } from '../types/ui';
import { toErrorMessage } from '../util/errors';

/** Minimal game shape for the updates manager (satisfied by InstalledGame). */
export interface BulkUpdateGame {
  appId: string;
  name: string;
  imageUrl?: string;
  heroImageUrl?: string;
}

export interface LuaGameUpdateStateEntry {
  appId: number;
  updatesEnabled: boolean;
  hasPins: boolean;
}

export interface GameUpdatesModalProps {
  /** Full library scan; every Lua entry is targeted, installed or not. */
  games: BulkUpdateGame[];
  /** Toast feedback in the hosting view (same StatusAlert as other actions). */
  onStatus: (text: string, type: StatusType) => void;
  /** Single library rescan after applying changes (immediate feedback). */
  onRefresh: () => void;
  /** X / Escape / overlay — dismiss (disabled while updates are being applied). */
  onClose: () => void;
}

type UpdatesFilter = 'all' | 'enabled' | 'blocked';

const FILTER_CYCLE: UpdatesFilter[] = ['all', 'enabled', 'blocked'];

function nextFilter(current: UpdatesFilter): UpdatesFilter {
  const idx = FILTER_CYCLE.indexOf(current);
  return FILTER_CYCLE[(idx + 1) % FILTER_CYCLE.length];
}

function filterLabel(filter: UpdatesFilter): string {
  switch (filter) {
    case 'all':
      return 'All';
    case 'enabled':
      return 'Updates On';
    case 'blocked':
      return 'Blocked';
  }
}

interface BulkProgress {
  action: 'block' | 'unblock';
  done: number;
  total: number;
}

/**
 * Searchable per-game and bulk update selector for Lua games, matching the
 * DLC / Achievements modal layout.
 */
export const GameUpdatesModal = ({ games, onStatus, onRefresh, onClose }: GameUpdatesModalProps) => {
  const [statesByAppId, setStatesByAppId] = useState<Record<number, LuaGameUpdateStateEntry>>({});
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [search, setSearch] = useState('');
  const [filter, setFilter] = useState<UpdatesFilter>('all');
  const [selectedIds, setSelectedIds] = useState<number[]>([]);
  const [busy, setBusy] = useState<BulkProgress | null>(null);
  const [thumbIndexById, setThumbIndexById] = useState<Record<number, number>>({});

  const appIds = useMemo(
    () => games.map((g) => Number(g.appId)).filter((id) => Number.isFinite(id) && id > 0),
    [games]
  );

  const loadStates = useCallback(
    async (isCancelled?: () => boolean) => {
      if (appIds.length === 0) {
        setStatesByAppId({});
        setLoadError(null);
        setLoading(false);
        return;
      }
      setLoading(true);
      setLoadError(null);
      try {
        const entries = await invoke<LuaGameUpdateStateEntry[]>('get_lua_game_update_states', { appIds });
        if (isCancelled?.()) return;
        const next: Record<number, LuaGameUpdateStateEntry> = {};
        for (const entry of entries || []) {
          next[entry.appId] = entry;
        }
        setStatesByAppId(next);
      } catch (err: unknown) {
        if (isCancelled?.()) return;
        setLoadError(toErrorMessage(err));
      } finally {
        if (!isCancelled?.()) setLoading(false);
      }
    },
    [appIds]
  );

  useEffect(() => {
    let cancelled = false;
    void loadStates(() => cancelled);
    return () => {
      cancelled = true;
    };
  }, [loadStates]);

  const rows = useMemo(
    () =>
      games.map((game) => {
        const id = Number(game.appId);
        const state = statesByAppId[id] ?? { appId: id, updatesEnabled: false, hasPins: false };
        const thumbUrls = buildHeroUrls(String(game.appId), game.heroImageUrl || game.imageUrl);
        return { game, id, thumbUrls, ...state };
      }),
    [games, statesByAppId]
  );

  const filteredRows = useMemo(() => {
    const q = search.trim().toLowerCase();
    return rows.filter((row) => {
      if (filter === 'enabled' && (!row.hasPins || !row.updatesEnabled)) return false;
      if (filter === 'blocked' && (!row.hasPins || row.updatesEnabled)) return false;
      if (!q) return true;
      return row.game.name.toLowerCase().includes(q) || row.game.appId.includes(q);
    });
  }, [rows, search, filter]);

  const summary = useMemo(() => {
    const pinnable = rows.filter((r) => r.hasPins);
    const enabled = pinnable.filter((r) => r.updatesEnabled).length;
    return { enabled, total: pinnable.length };
  }, [rows]);

  const selectableVisibleIds = useMemo(() => filteredRows.filter((r) => r.hasPins).map((r) => r.id), [filteredRows]);

  const allVisibleSelected =
    selectableVisibleIds.length > 0 && selectableVisibleIds.every((id) => selectedIds.includes(id));

  const toggleSelect = (appId: number, hasPins: boolean) => {
    if (!hasPins || busy !== null) return;
    setSelectedIds((prev) => (prev.includes(appId) ? prev.filter((id) => id !== appId) : [...prev, appId]));
  };

  const targetScope = useMemo(() => {
    if (selectedIds.length > 0) {
      const selectedSet = new Set(selectedIds);
      return rows.filter((r) => r.hasPins && selectedSet.has(r.id));
    }
    return filteredRows.filter((r) => r.hasPins);
  }, [filteredRows, rows, selectedIds]);

  const blockTargets = useMemo(() => targetScope.filter((r) => r.updatesEnabled), [targetScope]);
  const unblockTargets = useMemo(() => targetScope.filter((r) => !r.updatesEnabled), [targetScope]);

  const runApply = async (enabled: boolean) => {
    const targets = enabled ? unblockTargets : blockTargets;
    if (busy || targets.length === 0) return;
    const action = enabled ? 'unblock' : 'block';
    setBusy({ action, done: 0, total: targets.length });
    const failed: string[] = [];
    let ok = 0;

    for (let i = 0; i < targets.length; i++) {
      const target = targets[i];
      try {
        await invoke('set_lua_game_updates_enabled', {
          appId: target.id,
          enabled,
        });
        ok++;
        setStatesByAppId((prev) => ({
          ...prev,
          [target.id]: { appId: target.id, updatesEnabled: enabled, hasPins: true },
        }));
      } catch {
        failed.push(target.game.name);
      }
      setBusy({ action, done: i + 1, total: targets.length });
    }

    setBusy(null);
    setSelectedIds([]);
    onRefresh();
    const verb = enabled ? 'Unblocked updates' : 'Blocked updates';
    const summaryText =
      failed.length === 0
        ? `${verb} for ${ok} of ${targets.length} game${targets.length === 1 ? '' : 's'}.`
        : `${verb} for ${ok} of ${targets.length} games. Failed: ${failed.join(', ')}.`;
    onStatus(summaryText, failed.length === 0 ? 'success' : 'error');
  };

  const isBusy = busy !== null;
  const hasSelection = selectedIds.length > 0;

  return (
    <ModalShell
      title="Game Updates"
      onClose={() => {
        if (!isBusy) onClose();
      }}
      closeDisabled={isBusy}
      closeOnOverlayClick={false}
      containerClassName="dlc-modal"
      bodyClassName="dlc-modal-body"
    >
      {loading ? (
        <div className="dlc-modal-center">
          <p className="dlc-modal-muted">Loading game update states…</p>
        </div>
      ) : loadError ? (
        <div className="dlc-modal-center">
          <p className="dlc-modal-muted">{loadError}</p>
          <button type="button" className="dlc-btn dlc-btn-primary" onClick={() => void loadStates()}>
            Retry
          </button>
        </div>
      ) : (
        <>
          <div className="dlc-toolbar">
            <input
              type="text"
              className="dlc-search-input"
              placeholder="Search game by name or App ID..."
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              disabled={isBusy}
            />
            <button
              type="button"
              className={`dlc-toolbar-btn ${filter !== 'all' ? 'dlc-toolbar-btn--active' : ''}`}
              title={`Filter: ${filterLabel(filter)} (click to cycle)`}
              disabled={isBusy}
              onClick={() => setFilter((prev) => nextFilter(prev))}
            >
              {filterLabel(filter)}
            </button>
            <button
              type="button"
              className={`dlc-toolbar-btn ${allVisibleSelected ? 'dlc-toolbar-btn--active' : ''}`}
              disabled={isBusy || selectableVisibleIds.length === 0}
              onClick={() => {
                if (allVisibleSelected) {
                  setSelectedIds([]);
                } else {
                  setSelectedIds(selectableVisibleIds);
                }
              }}
            >
              Select All
            </button>
            <button
              type="button"
              className="dlc-toolbar-icon-btn"
              title="Refresh"
              aria-label="Refresh"
              disabled={isBusy}
              onClick={() => void loadStates()}
            >
              <RefreshIcon size={15} />
            </button>
          </div>

          <h4 className="ach-section-header dlc-section-header">
            {busy
              ? `${busy.action === 'block' ? 'BLOCKING' : 'UNBLOCKING'} UPDATES… ${busy.done}/${busy.total}`
              : `LUA LIBRARY, ${summary.enabled}/${summary.total} UPDATES ON`}
          </h4>

          {filteredRows.length === 0 ? (
            <div className="dlc-modal-center dlc-list-empty">
              <p className="dlc-modal-muted">
                {games.length === 0 ? 'No Lua games found in the library.' : 'No games match the current filter.'}
              </p>
            </div>
          ) : (
            <div className="dlc-list">
              {filteredRows.map((row) => {
                const checked = selectedIds.includes(row.id);
                const pillClass = !row.hasPins
                  ? 'dlc-status-pill--disabled'
                  : row.updatesEnabled
                    ? 'dlc-status-pill--installed'
                    : 'dlc-status-pill--missing';
                const pillText = !row.hasPins ? 'No pins' : row.updatesEnabled ? 'On' : 'Blocked';
                const thumbUrl = row.thumbUrls[thumbIndexById[row.id] ?? 0];
                return (
                  <div
                    key={row.id}
                    className={`dlc-row ${checked ? 'dlc-row--selected' : ''}`}
                    onClick={() => toggleSelect(row.id, row.hasPins)}
                    title={!row.hasPins ? 'This Lua file has no manifest pins to toggle.' : undefined}
                  >
                    {thumbUrl ? (
                      <img
                        className="dlc-row-thumb"
                        src={thumbUrl}
                        alt=""
                        loading="lazy"
                        onError={() =>
                          setThumbIndexById((prev) => ({
                            ...prev,
                            [row.id]: (prev[row.id] ?? 0) + 1,
                          }))
                        }
                      />
                    ) : (
                      <div className="dlc-row-thumb dlc-row-thumb--empty">LUA</div>
                    )}
                    <div className="dlc-row-info">
                      <div className="dlc-row-title">{row.game.name}</div>
                      <div className="dlc-row-sub">
                        <span>App ID {row.game.appId}</span>
                      </div>
                    </div>
                    <div className="dlc-row-badges">
                      <span className={`dlc-status-pill ${pillClass}`}>{pillText}</span>
                    </div>
                    <input
                      type="checkbox"
                      className="dlc-row-check"
                      checked={checked}
                      disabled={!row.hasPins || isBusy}
                      aria-label={`Select ${row.game.name}`}
                      onClick={(e) => e.stopPropagation()}
                      onChange={() => toggleSelect(row.id, row.hasPins)}
                    />
                  </div>
                );
              })}
            </div>
          )}

          <div className="dlc-footer">
            <button
              type="button"
              className="dlc-btn dlc-btn-primary dlc-footer-btn"
              disabled={isBusy || blockTargets.length === 0}
              onClick={() => void runApply(false)}
            >
              {busy?.action === 'block'
                ? 'Blocking…'
                : hasSelection
                  ? `Block Selected (${blockTargets.length})`
                  : `Block All (${blockTargets.length})`}
            </button>
            <button
              type="button"
              className="dlc-btn dlc-btn-ghost dlc-footer-btn"
              disabled={isBusy || unblockTargets.length === 0}
              onClick={() => void runApply(true)}
            >
              {busy?.action === 'unblock'
                ? 'Unblocking…'
                : hasSelection
                  ? `Unblock Selected (${unblockTargets.length})`
                  : `Unblock All (${unblockTargets.length})`}
            </button>
          </div>
        </>
      )}
    </ModalShell>
  );
};
