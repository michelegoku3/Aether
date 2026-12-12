import { useEffect, useMemo, useState } from 'react';
import { ModalShell } from '../ui/ModalShell';
import { useDlcManager, type DlcFilter } from '../hooks/useDlcManager';
import { getSettings } from '../hooks/useSettings';
import type { DlcBundleSource, DlcCatalogEntry, DlcLocalStatus, DlcUnlockerKind } from '../types/dlc';

export interface AddDlcModalProps {
  appId: number;
  gameName: string;
  onClose: () => void;
}

type DepotSourceOption = 'luaToolsSingle' | DlcBundleSource;

function formatBytes(bytes: number | null): string {
  if (!bytes || bytes <= 0) return '';
  const gb = bytes / (1024 * 1024 * 1024);
  if (gb >= 1) return `${gb.toFixed(1)} GB`;
  const mb = bytes / (1024 * 1024);
  if (mb >= 1) return `${mb.toFixed(0)} MB`;
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

function statusLabel(status: DlcLocalStatus): string {
  switch (status) {
    case 'installed':
      return 'Installed';
    case 'added':
      return 'Added';
    case 'disabled':
      return 'Disabled';
    case 'needsManifest':
      return 'Needs Manifest';
    case 'missing':
      return 'Missing';
  }
}

export function AddDlcModal({ appId, gameName, onClose }: AddDlcModalProps) {
  const [showDepotBox, setShowDepotBox] = useState(false);

  useEffect(() => {
    getSettings()
      .then((s) => setShowDepotBox(Boolean(s.show_depotbox_source)))
      .catch(() => {});
  }, []);
  const {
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
  } = useDlcManager(appId);

  const [depotSource, setDepotSource] = useState<DepotSourceOption>('luaToolsSingle');
  const [unlockerKind, setUnlockerKind] = useState<DlcUnlockerKind>('smokeApi');
  const [unlockAll, setUnlockAll] = useState(true);

  const isBusy = state.phase === 'ready' && state.busy.kind !== 'idle';

  const summary = useMemo(() => {
    if (state.phase !== 'ready') return { active: 0, total: 0, depotCount: 0 };
    const dlcs = state.catalog.dlcs;
    const active = dlcs.filter((d) => d.status === 'installed' || d.status === 'added').length;
    const depotCount = dlcs.filter((d) => d.kind === 'depot').length;
    return { active, total: dlcs.length, depotCount };
  }, [state]);

  const selectedEntries = useMemo(() => {
    if (state.phase !== 'ready') return { entitlements: [] as DlcCatalogEntry[], depots: [] as DlcCatalogEntry[] };
    const set = new Set(state.selectedIds);
    const chosen = state.catalog.dlcs.filter((d) => set.has(d.appId));
    return {
      entitlements: chosen.filter((d) => d.kind === 'entitlement'),
      depots: chosen.filter((d) => d.kind === 'depot'),
    };
  }, [state]);

  const allVisibleSelected =
    state.phase === 'ready' &&
    filteredDlcs.length > 0 &&
    filteredDlcs.every((d) => state.selectedIds.includes(d.appId));

  const handleBulkEntitlementAdd = async () => {
    const ids = selectedEntries.entitlements.map((d) => d.appId);
    if (ids.length === 0) return;
    await applyLuaDlcs(ids, 'entitlement').catch(() => {});
  };

  const handleBulkDepotAdd = async () => {
    const ids = selectedEntries.depots.map((d) => d.appId);
    if (ids.length === 0) return;
    if (depotSource === 'luaToolsSingle') {
      await applyLuaDlcs(ids, 'luaToolsSingle').catch(() => {});
    } else {
      await applyLuaDlcs(ids, 'bundleExtract', depotSource).catch(() => {});
    }
  };

  const handleInstallUnlocker = async () => {
    if (state.phase !== 'ready') return;
    const ids = unlockAll
      ? state.catalog.dlcs.map((d) => d.appId)
      : state.selectedIds.length > 0
        ? state.selectedIds
        : state.catalog.dlcs.map((d) => d.appId);
    await installUnlocker(unlockerKind, ids, unlockAll).catch(() => {});
  };

  const title = state.phase === 'ready' ? `Add DLCs — ${state.catalog.baseName}` : `Add DLCs — ${gameName}`;

  return (
    <ModalShell title={title} onClose={onClose} containerClassName="dlc-modal" bodyClassName="dlc-modal-body">
      {state.phase === 'loading' && (
        <div className="dlc-modal-center">
          <p className="dlc-modal-muted">Loading DLC catalog for App ID {appId}...</p>
        </div>
      )}

      {state.phase === 'error' && (
        <div className="dlc-modal-center">
          <p className="dlc-modal-error">{state.message}</p>
          <button type="button" className="dlc-btn dlc-btn-primary" onClick={() => void loadCatalog(true)}>
            Retry
          </button>
        </div>
      )}

      {state.phase === 'ready' && (
        <>
          <div className="dlc-modal-topbar">
            <div className="dlc-modal-meta">
              <span className={`dlc-pill ${state.catalog.isDlcOnlyLua ? 'dlc-pill--owned' : 'dlc-pill--lua'}`}>
                {state.catalog.isDlcOnlyLua ? 'Owned · DLC-Only' : 'Lua Game'}
              </span>
              <span className="dlc-modal-summary">
                {summary.active} of {summary.total} active
              </span>
            </div>
            <div className="dlc-modal-tabs" role="tablist">
              <button
                type="button"
                role="tab"
                aria-selected={state.tab === 'lua'}
                className={`dlc-tab ${state.tab === 'lua' ? 'dlc-tab--active' : ''}`}
                onClick={() => dispatch({ type: 'SET_TAB', tab: 'lua' })}
              >
                AetherDLL (.lua)
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={state.tab === 'unlocker'}
                className={`dlc-tab ${state.tab === 'unlocker' ? 'dlc-tab--active' : ''}`}
                onClick={() => dispatch({ type: 'SET_TAB', tab: 'unlocker' })}
              >
                DLL Unlocker
              </button>
              <button
                type="button"
                className="dlc-btn dlc-btn-ghost"
                disabled={isBusy}
                onClick={() => void loadCatalog(true)}
              >
                Refresh
              </button>
            </div>
          </div>

          {state.lastNotice && (
            <div className={`dlc-notice dlc-notice--${state.lastNotice.kind}`}>
              <span>{state.lastNotice.text}</span>
              <button
                type="button"
                className="dlc-notice-close"
                aria-label="Dismiss notice"
                onClick={() => dispatch({ type: 'SET_NOTICE', notice: null })}
              >
                &times;
              </button>
            </div>
          )}

          {state.busy.kind === 'applyingLua' && <div className="dlc-busy-banner">{state.busy.label}</div>}

          {state.tab === 'lua' && (
            <>
              <div className="dlc-toolbar">
                <input
                  type="text"
                  className="dlc-search-input"
                  placeholder="Search DLC by name or App ID..."
                  value={state.search}
                  onChange={(e) => dispatch({ type: 'SET_SEARCH', search: e.target.value })}
                />
                <div className="dlc-filter-group">
                  {(['all', 'missing', 'active', 'depot', 'entitlement'] as DlcFilter[]).map((f) => (
                    <button
                      key={f}
                      type="button"
                      className={`dlc-filter-btn ${state.filter === f ? 'dlc-filter-btn--active' : ''}`}
                      onClick={() => dispatch({ type: 'SET_FILTER', filter: f })}
                    >
                      {f === 'all'
                        ? 'All'
                        : f === 'missing'
                          ? 'Missing'
                          : f === 'active'
                            ? 'Active'
                            : f === 'depot'
                              ? 'Depot'
                              : 'Entitlement'}
                    </button>
                  ))}
                </div>
              </div>

              {filteredDlcs.length === 0 ? (
                <div className="dlc-modal-center">
                  <p className="dlc-modal-muted">
                    {state.catalog.dlcs.length === 0
                      ? 'No released DLCs were found for this game.'
                      : 'No DLCs match the current filter.'}
                  </p>
                </div>
              ) : (
                <>
                  <div className="dlc-list-header">
                    <label className="dlc-select-all">
                      <input
                        type="checkbox"
                        checked={allVisibleSelected}
                        onChange={() => {
                          if (allVisibleSelected) {
                            dispatch({ type: 'CLEAR_SELECTION' });
                          } else {
                            dispatch({ type: 'SELECT_MANY', dlcIds: filteredDlcs.map((d) => d.appId) });
                          }
                        }}
                      />
                      <span>Select visible ({filteredDlcs.length})</span>
                    </label>
                    {state.selectedIds.length > 0 && (
                      <span className="dlc-selected-count">{state.selectedIds.length} selected</span>
                    )}
                  </div>

                  <div className="dlc-list">
                    {filteredDlcs.map((dlc) => {
                      const checked = state.selectedIds.includes(dlc.appId);
                      const probe = state.probedLuaTools[dlc.appId];
                      const sizeText = formatBytes(dlc.sizeBytes);
                      const rowBusy =
                        (state.busy.kind === 'togglingDlc' ||
                          state.busy.kind === 'removingDlc' ||
                          state.busy.kind === 'probingLuaTools') &&
                        state.busy.dlcId === dlc.appId;

                      return (
                        <div key={dlc.appId} className="dlc-row">
                          <input
                            type="checkbox"
                            className="dlc-row-check"
                            checked={checked}
                            aria-label={`Select ${dlc.name}`}
                            onChange={() => dispatch({ type: 'TOGGLE_SELECT', dlcId: dlc.appId })}
                          />
                          {dlc.imageUrl ? (
                            <img className="dlc-row-thumb" src={dlc.imageUrl} alt="" loading="lazy" />
                          ) : (
                            <div className="dlc-row-thumb dlc-row-thumb--empty">DLC</div>
                          )}
                          <div className="dlc-row-info">
                            <div className="dlc-row-title">{dlc.name}</div>
                            <div className="dlc-row-sub">
                              <span>App ID {dlc.appId}</span>
                              <span className={`dlc-kind-pill dlc-kind-pill--${dlc.kind}`}>
                                {dlc.kind === 'depot' ? (sizeText ? `Depot · ${sizeText}` : 'Depot') : 'Entitlement'}
                              </span>
                              <span className={`dlc-status-pill dlc-status-pill--${dlc.status}`}>
                                {statusLabel(dlc.status)}
                              </span>
                              {probe && (
                                <span
                                  className={`dlc-probe-pill ${probe.canGenerate ? 'dlc-probe-pill--ok' : 'dlc-probe-pill--miss'}`}
                                >
                                  {probe.canGenerate
                                    ? `LT: ${probe.haveCount}/${probe.depotCount} keys`
                                    : 'LT: No keys'}
                                </span>
                              )}
                            </div>
                          </div>
                          <div className="dlc-row-actions">
                            {!dlc.inLuaActive && !dlc.inLuaDisabled && dlc.kind === 'entitlement' && (
                              <button
                                type="button"
                                className="dlc-btn dlc-btn-primary"
                                disabled={isBusy}
                                onClick={() => void applyLuaDlcs([dlc.appId], 'entitlement').catch(() => {})}
                              >
                                Add
                              </button>
                            )}
                            {!dlc.inLuaActive && !dlc.inLuaDisabled && dlc.kind === 'depot' && (
                              <>
                                <button
                                  type="button"
                                  className="dlc-btn dlc-btn-ghost"
                                  disabled={isBusy}
                                  onClick={() => void probeLuaToolsDlc(dlc.appId).catch(() => {})}
                                >
                                  {rowBusy && state.busy.kind === 'probingLuaTools' ? 'Checking...' : 'Check LT'}
                                </button>
                                {probe?.canGenerate && (
                                  <button
                                    type="button"
                                    className="dlc-btn dlc-btn-primary"
                                    disabled={isBusy}
                                    onClick={() => void applyLuaDlcs([dlc.appId], 'luaToolsSingle').catch(() => {})}
                                  >
                                    Add via LT
                                  </button>
                                )}
                              </>
                            )}
                            {dlc.inLuaActive && (
                              <>
                                <button
                                  type="button"
                                  className="dlc-btn dlc-btn-ghost"
                                  disabled={isBusy}
                                  onClick={() => void toggleLuaDlc(dlc.appId, false).catch(() => {})}
                                >
                                  {rowBusy ? '...' : 'Disable'}
                                </button>
                                <button
                                  type="button"
                                  className="dlc-btn dlc-btn-danger"
                                  disabled={isBusy}
                                  onClick={() => void removeLuaDlc(dlc.appId).catch(() => {})}
                                >
                                  Remove
                                </button>
                              </>
                            )}
                            {dlc.inLuaDisabled && (
                              <>
                                <button
                                  type="button"
                                  className="dlc-btn dlc-btn-primary"
                                  disabled={isBusy}
                                  onClick={() => void toggleLuaDlc(dlc.appId, true).catch(() => {})}
                                >
                                  {rowBusy ? '...' : 'Enable'}
                                </button>
                                <button
                                  type="button"
                                  className="dlc-btn dlc-btn-danger"
                                  disabled={isBusy}
                                  onClick={() => void removeLuaDlc(dlc.appId).catch(() => {})}
                                >
                                  Remove
                                </button>
                              </>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </>
              )}

              <div className="dlc-footer">
                <div className="dlc-footer-group">
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-primary"
                    disabled={isBusy || selectedEntries.entitlements.length === 0}
                    onClick={() => void handleBulkEntitlementAdd()}
                  >
                    Add Entitlements ({selectedEntries.entitlements.length})
                  </button>
                </div>
                <div className="dlc-footer-group">
                  <select
                    className="dlc-source-select"
                    aria-label="Depot DLC source"
                    value={depotSource}
                    disabled={isBusy}
                    onChange={(e) => setDepotSource(e.target.value as DepotSourceOption)}
                  >
                    <option value="luaToolsSingle">LuaTools (Single DLC)</option>
                    <option value="hubcap">Hubcap (Base Bundle)</option>
                    <option value="ryuu">Ryuu (Base Bundle)</option>
                    <option value="luaTools">LuaTools (Base Bundle)</option>
                    {showDepotBox && <option value="depotBox">DepotBox (Base Bundle)</option>}
                  </select>
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-primary"
                    disabled={isBusy || selectedEntries.depots.length === 0}
                    onClick={() => void handleBulkDepotAdd()}
                  >
                    Add Depots ({selectedEntries.depots.length})
                  </button>
                </div>
              </div>
            </>
          )}

          {state.tab === 'unlocker' && (
            <div className="dlc-unlocker-panel">
              <div className="dlc-unlocker-status-card">
                <div className="dlc-unlocker-stat">
                  <span className="dlc-unlocker-label">Current Unlocker</span>
                  <strong className="dlc-unlocker-value">
                    {state.catalog.unlockerStatus.installedKind === 'smokeApi'
                      ? 'SmokeAPI'
                      : state.catalog.unlockerStatus.installedKind === 'creamApi'
                        ? 'CreamAPI'
                        : 'Not installed'}
                  </strong>
                </div>
                <div className="dlc-unlocker-stat">
                  <span className="dlc-unlocker-label">Detected Steam API DLLs</span>
                  <strong className="dlc-unlocker-value">
                    64-bit: {state.catalog.unlockerStatus.steamApi64Count} &middot; 32-bit:{' '}
                    {state.catalog.unlockerStatus.steamApi32Count}
                  </strong>
                </div>
                <div className="dlc-unlocker-stat">
                  <span className="dlc-unlocker-label">Original Backups (_o.dll)</span>
                  <strong className="dlc-unlocker-value">{state.catalog.unlockerStatus.backupCount}</strong>
                </div>
              </div>

              {summary.depotCount > 0 && (
                <p className="dlc-unlocker-note">
                  DLL unlockers unlock entitlements in-game. This game has {summary.depotCount} depot DLC(s) with
                  separate content files — add them in the AetherDLL (.lua) tab as well so Steam downloads their files.
                </p>
              )}

              <div className="dlc-unlocker-choices">
                <label
                  className={`dlc-unlocker-card ${unlockerKind === 'smokeApi' ? 'dlc-unlocker-card--active' : ''}`}
                >
                  <input
                    type="radio"
                    name="unlockerKind"
                    checked={unlockerKind === 'smokeApi'}
                    onChange={() => setUnlockerKind('smokeApi')}
                  />
                  <div>
                    <strong>SmokeAPI (Recommended)</strong>
                    <p>Modern Steam API unlocker with v4 JSON config and automatic inventory injection.</p>
                  </div>
                </label>

                <label
                  className={`dlc-unlocker-card ${unlockerKind === 'creamApi' ? 'dlc-unlocker-card--active' : ''}`}
                >
                  <input
                    type="radio"
                    name="unlockerKind"
                    checked={unlockerKind === 'creamApi'}
                    onChange={() => setUnlockerKind('creamApi')}
                  />
                  <div>
                    <strong>CreamAPI</strong>
                    <p>Classic Steam API unlocker configured via cream_api.ini.</p>
                  </div>
                </label>
              </div>

              <label className="dlc-unlocker-toggle">
                <input type="checkbox" checked={unlockAll} onChange={(e) => setUnlockAll(e.target.checked)} />
                <span>Unlock all DLCs (uncheck to unlock only the DLCs selected in the list)</span>
              </label>

              <div className="dlc-unlocker-actions">
                <button
                  type="button"
                  className="dlc-btn dlc-btn-primary"
                  disabled={isBusy || !state.catalog.unlockerStatus.canInstall}
                  onClick={() => void handleInstallUnlocker()}
                >
                  {state.busy.kind === 'installingUnlocker'
                    ? 'Installing...'
                    : `Install / Update ${unlockerKind === 'smokeApi' ? 'SmokeAPI' : 'CreamAPI'}`}
                </button>
                <button
                  type="button"
                  className="dlc-btn dlc-btn-danger"
                  disabled={
                    isBusy ||
                    (state.catalog.unlockerStatus.installedKind === 'none' &&
                      state.catalog.unlockerStatus.backupCount === 0)
                  }
                  onClick={() => void uninstallUnlocker().catch(() => {})}
                >
                  {state.busy.kind === 'uninstallingUnlocker' ? 'Restoring...' : 'Uninstall & Restore Original DLL'}
                </button>
              </div>
            </div>
          )}
        </>
      )}
    </ModalShell>
  );
}
