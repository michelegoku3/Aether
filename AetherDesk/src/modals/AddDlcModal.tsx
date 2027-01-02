import { useEffect, useMemo, useState } from 'react';
import { ModalShell } from '../ui/ModalShell';
import { RefreshIcon } from '../ui/icons';
import { toast } from '../ui/toastStore';
import { isDlcSelectable, useDlcManager, type DlcFilter } from '../hooks/useDlcManager';
import { getSettings } from '../hooks/useSettings';
import type { DlcBundleSource, DlcCatalogEntry, DlcLocalStatus, DlcUnlockerKind } from '../types/dlc';

export interface AddDlcModalProps {
  appId: number;
  gameName: string;
  onClose: () => void;
}

type DepotSourceOption = 'luaToolsSingle' | DlcBundleSource;

const FILTER_CYCLE: DlcFilter[] = ['all', 'unlocked', 'locked'];

function nextFilter(current: DlcFilter): DlcFilter {
  const idx = FILTER_CYCLE.indexOf(current);
  return FILTER_CYCLE[(idx + 1) % FILTER_CYCLE.length];
}

function filterLabel(filter: DlcFilter): string {
  switch (filter) {
    case 'all':
      return 'All';
    case 'unlocked':
      return 'Unlocked';
    case 'locked':
      return 'Locked';
  }
}

function statusLabel(status: DlcLocalStatus): string {
  switch (status) {
    case 'installed':
    case 'added':
      return 'Unlocked';
    case 'disabled':
      return 'Disabled';
    case 'needsManifest':
    case 'missing':
      return 'Locked';
    case 'unreleased':
      return 'No Release';
  }
}

export function AddDlcModal({ appId, gameName, onClose }: AddDlcModalProps) {
  const [showDepotBox, setShowDepotBox] = useState(false);
  const [showDepotSourceModal, setShowDepotSourceModal] = useState(false);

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
    applySelectedDlcs,
    disableLuaDlcs,
    removeLuaDlcs,
    probeLuaToolsDlcs,
    installUnlocker,
    uninstallUnlocker,
  } = useDlcManager(appId);

  const [depotSource, setDepotSource] = useState<DepotSourceOption>('luaToolsSingle');
  const [unlockerKind, setUnlockerKind] = useState<DlcUnlockerKind>('smokeApi');
  const [failedImages, setFailedImages] = useState<Record<number, true>>({});

  const isBusy = state.phase === 'ready' && state.busy.kind !== 'idle';

  const summary = useMemo(() => {
    if (state.phase !== 'ready') return { active: 0, total: 0 };
    const releasable = state.catalog.dlcs.filter(isDlcSelectable);
    const active = releasable.filter((d) => d.status === 'installed' || d.status === 'added').length;
    return { active, total: releasable.length };
  }, [state]);

  const selectedGroups = useMemo(() => {
    if (state.phase !== 'ready') {
      return {
        all: [] as DlcCatalogEntry[],
        reenableIds: [] as number[],
        entitlementIds: [] as number[],
        depotIds: [] as number[],
        activeIds: [] as number[],
        removableIds: [] as number[],
      };
    }
    const set = new Set(state.selectedIds);
    const chosen = state.catalog.dlcs.filter((d) => set.has(d.appId));
    const reenableIds = chosen.filter((d) => d.inLuaDisabled).map((d) => d.appId);
    const entitlementIds = chosen
      .filter((d) => d.kind === 'entitlement' && !d.inLuaActive && !d.inLuaDisabled)
      .map((d) => d.appId);
    const depotIds = chosen
      .filter((d) => d.kind === 'depot' && (d.status === 'missing' || d.status === 'needsManifest'))
      .map((d) => d.appId);
    const activeIds = chosen.filter((d) => d.inLuaActive).map((d) => d.appId);
    const removableIds = chosen.filter((d) => d.inLuaActive || d.inLuaDisabled).map((d) => d.appId);
    return { all: chosen, reenableIds, entitlementIds, depotIds, activeIds, removableIds };
  }, [state]);

  const canAddSelected =
    selectedGroups.reenableIds.length > 0 ||
    selectedGroups.entitlementIds.length > 0 ||
    selectedGroups.depotIds.length > 0;

  const selectableVisibleDlcs = useMemo(() => filteredDlcs.filter(isDlcSelectable), [filteredDlcs]);

  const allVisibleSelected =
    state.phase === 'ready' &&
    selectableVisibleDlcs.length > 0 &&
    selectableVisibleDlcs.every((d) => state.selectedIds.includes(d.appId));

  const luaToolsProbeSummary = useMemo(() => {
    if (state.phase !== 'ready' || selectedGroups.depotIds.length === 0) return null;
    const probes = selectedGroups.depotIds
      .map((id) => state.probedLuaTools[id])
      .filter((p): p is NonNullable<typeof p> => Boolean(p));
    if (probes.length === 0) return null;
    const readyCount = probes.filter((p) => p.canGenerate).length;
    return { readyCount, total: selectedGroups.depotIds.length, probed: probes.length };
  }, [state, selectedGroups.depotIds]);

  const handleAddClick = () => {
    if (!canAddSelected) return;
    if (selectedGroups.depotIds.length > 0) {
      setShowDepotSourceModal(true);
      void probeLuaToolsDlcs(selectedGroups.depotIds);
      return;
    }
    void applySelectedDlcs({
      reenableIds: selectedGroups.reenableIds,
      entitlementIds: selectedGroups.entitlementIds,
    }).catch(() => {});
  };

  const handleConfirmDepotSource = () => {
    setShowDepotSourceModal(false);
    void applySelectedDlcs({
      reenableIds: selectedGroups.reenableIds,
      entitlementIds: selectedGroups.entitlementIds,
      depotIds: selectedGroups.depotIds,
      depotMode: depotSource === 'luaToolsSingle' ? 'luaToolsSingle' : 'bundleExtract',
      depotSource: depotSource === 'luaToolsSingle' ? undefined : depotSource,
    }).catch(() => {});
  };

  const handleInstallUnlocker = async () => {
    if (state.phase !== 'ready') return;
    if (!state.catalog.installed) {
      toast.error('Tools require the selected game to be installed locally.');
      return;
    }
    const allIds = state.catalog.dlcs.filter(isDlcSelectable).map((d) => d.appId);
    await installUnlocker(unlockerKind, allIds, true).catch(() => {});
  };

  const displayGameName = state.phase === 'ready' ? state.catalog.baseName : gameName;
  const title = (
    <>
      Add DLCs: <strong style={{ color: '#ffffff' }}>{displayGameName}</strong> ({appId})
    </>
  );

  const depotSourceOptions: Array<{ value: DepotSourceOption; label: string; description: string }> = [
    {
      value: 'luaToolsSingle',
      label: 'LuaTools (Single DLC)',
      description: 'Fetch decryption keys for each selected DLC individually.',
    },
    {
      value: 'hubcap',
      label: 'Hubcap (Base Bundle)',
      description: 'Extract selected DLC keys and manifests from the Hubcap game package.',
    },
    {
      value: 'ryuu',
      label: 'Ryuu (Base Bundle)',
      description: 'Extract selected DLC keys and manifests from the Ryuu game package.',
    },
    {
      value: 'luaTools',
      label: 'LuaTools (Base Bundle)',
      description: 'Extract selected DLC keys and manifests from the full LuaTools game package.',
    },
    ...(showDepotBox
      ? [
          {
            value: 'depotBox' as DepotSourceOption,
            label: 'DepotBox (Base Bundle)',
            description: 'Extract selected DLC keys and manifests from the DepotBox game package.',
          },
        ]
      : []),
  ];

  return (
    <>
      <ModalShell
        title={title}
        onClose={onClose}
        closeDisabled={isBusy}
        closeOnOverlayClick={false}
        closeOnEscape={!showDepotSourceModal}
        containerClassName={`dlc-modal${state.phase === 'ready' && state.tab === 'lua' ? ' dlc-modal--lua' : ''}`}
        bodyClassName="dlc-modal-body"
      >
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
            <div className="version-tabs dlc-tabs" role="tablist">
              <button
                type="button"
                role="tab"
                aria-selected={state.tab === 'lua'}
                className={`version-tab${state.tab === 'lua' ? ' active' : ''}`}
                onClick={() => dispatch({ type: 'SET_TAB', tab: 'lua' })}
              >
                AetherDLL
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={state.tab === 'unlocker'}
                className={`version-tab${state.tab === 'unlocker' ? ' active' : ''}`}
                onClick={() => dispatch({ type: 'SET_TAB', tab: 'unlocker' })}
              >
                Tools
              </button>
            </div>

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
                  <button
                    type="button"
                    className={`dlc-toolbar-btn ${state.filter !== 'all' ? 'dlc-toolbar-btn--active' : ''}`}
                    title={`Filter: ${filterLabel(state.filter)} (click to cycle)`}
                    onClick={() => dispatch({ type: 'SET_FILTER', filter: nextFilter(state.filter) })}
                  >
                    {filterLabel(state.filter)}
                  </button>
                  <button
                    type="button"
                    className={`dlc-toolbar-btn ${allVisibleSelected ? 'dlc-toolbar-btn--active' : ''}`}
                    disabled={selectableVisibleDlcs.length === 0}
                    onClick={() => {
                      if (allVisibleSelected) {
                        dispatch({ type: 'CLEAR_SELECTION' });
                      } else {
                        dispatch({ type: 'SELECT_MANY', dlcIds: selectableVisibleDlcs.map((d) => d.appId) });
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
                    onClick={() => void loadCatalog(true)}
                  >
                    <RefreshIcon size={15} />
                  </button>
                </div>

                <h4 className="ach-section-header dlc-section-header">
                  {state.catalog.isDlcOnlyLua ? 'OWNED GAME' : 'LUA GAME'}, {summary.active}/{summary.total} ACTIVE DLCs
                </h4>

                {filteredDlcs.length === 0 ? (
                  <div className="dlc-modal-center dlc-list-empty">
                    <p className="dlc-modal-muted">
                      {state.catalog.dlcs.length === 0
                        ? 'No released DLCs were found for this game.'
                        : 'No DLCs match the current filter.'}
                    </p>
                  </div>
                ) : (
                  <div className="dlc-list">
                    {filteredDlcs.map((dlc) => {
                      const unselectable = !isDlcSelectable(dlc);
                      const checked = !unselectable && state.selectedIds.includes(dlc.appId);
                      return (
                        <div
                          key={dlc.appId}
                          className={`dlc-row ${checked ? 'dlc-row--selected' : ''} ${unselectable ? 'dlc-row--unreleased' : ''}`}
                          onClick={() => {
                            if (!unselectable) {
                              dispatch({ type: 'TOGGLE_SELECT', dlcId: dlc.appId });
                            }
                          }}
                        >
                          {dlc.imageUrl && !failedImages[dlc.appId] ? (
                            <img
                              className="dlc-row-thumb"
                              src={dlc.imageUrl}
                              alt=""
                              loading="lazy"
                              onError={() => setFailedImages((prev) => ({ ...prev, [dlc.appId]: true }))}
                            />
                          ) : (
                            <div className="dlc-row-thumb dlc-row-thumb--empty">DLC</div>
                          )}
                          <div className="dlc-row-info">
                            <div className="dlc-row-title">{dlc.name}</div>
                            <div className="dlc-row-sub">
                              <span>App ID {dlc.appId}</span>
                            </div>
                          </div>
                          <div className="dlc-row-badges">
                            <span className={`dlc-kind-pill dlc-kind-pill--${dlc.kind}`}>
                              {dlc.kind === 'depot' ? 'Depot' : 'Base'}
                            </span>
                            <span className={`dlc-status-pill dlc-status-pill--${dlc.status}`}>
                              {statusLabel(dlc.status)}
                            </span>
                          </div>
                          <input
                            type="checkbox"
                            className="dlc-row-check"
                            checked={checked}
                            disabled={unselectable}
                            aria-label={`Select ${dlc.name}`}
                            onClick={(e) => e.stopPropagation()}
                            onChange={() => {
                              if (!unselectable) {
                                dispatch({ type: 'TOGGLE_SELECT', dlcId: dlc.appId });
                              }
                            }}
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
                    disabled={isBusy || !canAddSelected}
                    onClick={handleAddClick}
                  >
                    Add
                  </button>
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-ghost dlc-footer-btn"
                    disabled={isBusy || selectedGroups.activeIds.length === 0}
                    onClick={() => void disableLuaDlcs(selectedGroups.activeIds).catch(() => {})}
                  >
                    Disable
                  </button>
                  {state.catalog.isDlcOnlyLua && (
                    <button
                      type="button"
                      className="dlc-btn dlc-btn-danger dlc-footer-btn"
                      disabled={isBusy || selectedGroups.removableIds.length === 0}
                      onClick={() => void removeLuaDlcs(selectedGroups.removableIds).catch(() => {})}
                    >
                      Remove
                    </button>
                  )}
                </div>
              </>
            )}

            {state.tab === 'unlocker' && (
              <div className="dlc-unlocker-panel">
                <p className="dlc-unlocker-note">
                  Enable Tools only if, after adding DLCs in AetherDLL, they still cannot be played because they remain
                  locked in-game.
                </p>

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
                    <span className="dlc-unlocker-label">Original Backups</span>
                    <strong className="dlc-unlocker-value">{state.catalog.unlockerStatus.backupCount}</strong>
                  </div>
                </div>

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
                    <div className="dlc-unlocker-card-content">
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
                    <div className="dlc-unlocker-card-content">
                      <strong>CreamAPI</strong>
                      <p>Classic Steam API unlocker configured via cream_api.ini.</p>
                    </div>
                  </label>
                </div>

                <div className="dlc-unlocker-actions">
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-primary dlc-unlocker-action-btn"
                    disabled={isBusy || (state.catalog.installed && !state.catalog.unlockerStatus.canInstall)}
                    onClick={() => void handleInstallUnlocker()}
                  >
                    {state.busy.kind === 'installingUnlocker' ? 'Installing...' : 'Install'}
                  </button>
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-danger dlc-unlocker-action-btn"
                    disabled={
                      isBusy ||
                      !state.catalog.installed ||
                      (state.catalog.unlockerStatus.installedKind === 'none' &&
                        state.catalog.unlockerStatus.backupCount === 0)
                    }
                    onClick={() => void uninstallUnlocker().catch(() => {})}
                  >
                    {state.busy.kind === 'uninstallingUnlocker' ? 'Uninstalling...' : 'Uninstall'}
                  </button>
                </div>
              </div>
            )}
          </>
        )}
      </ModalShell>

      {showDepotSourceModal && (
        <ModalShell
          title="Decryption Keys Required"
          onClose={() => setShowDepotSourceModal(false)}
          containerClassName="dlc-source-modal"
          bodyClassName="dlc-source-modal-body"
        >
          <p className="dlc-source-modal-desc">
            {selectedGroups.depotIds.length === 1
              ? 'One of the selected DLCs requires decryption keys and manifest files. Choose a source to fetch them from:'
              : `${selectedGroups.depotIds.length} of the selected DLCs require decryption keys and manifest files. Choose a source to fetch them from:`}
          </p>

          <div className="dlc-source-options">
            {depotSourceOptions.map((opt) => (
              <label
                key={opt.value}
                className={`dlc-source-option ${depotSource === opt.value ? 'dlc-source-option--active' : ''}`}
              >
                <input
                  type="radio"
                  name="depotSource"
                  checked={depotSource === opt.value}
                  onChange={() => setDepotSource(opt.value)}
                />
                <div className="dlc-source-option-body">
                  <div className="dlc-source-option-head">
                    <strong>{opt.label}</strong>
                    {opt.value === 'luaToolsSingle' && luaToolsProbeSummary && (
                      <span
                        className={`dlc-probe-pill ${
                          luaToolsProbeSummary.readyCount === luaToolsProbeSummary.total
                            ? 'dlc-probe-pill--ok'
                            : 'dlc-probe-pill--miss'
                        }`}
                      >
                        {luaToolsProbeSummary.readyCount > 0
                          ? `${luaToolsProbeSummary.readyCount}/${luaToolsProbeSummary.total} available`
                          : 'No keys'}
                      </span>
                    )}
                  </div>
                  <p>{opt.description}</p>
                </div>
              </label>
            ))}
          </div>

          <div className="dlc-source-modal-actions">
            <button type="button" className="dlc-btn dlc-btn-primary dlc-footer-btn" onClick={handleConfirmDepotSource}>
              Add
            </button>
            <button
              type="button"
              className="dlc-btn dlc-btn-ghost dlc-footer-btn"
              onClick={() => setShowDepotSourceModal(false)}
            >
              Cancel
            </button>
          </div>
        </ModalShell>
      )}
    </>
  );
}
