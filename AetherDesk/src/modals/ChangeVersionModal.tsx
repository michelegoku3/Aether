import React, { useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useAcquisitionState } from '../hooks/useAcquisitionState';
import { useModalDismiss } from '../hooks/useModalDismiss';
import { toErrorMessage } from '../util/errors';
import { useGameBuilds, BuildInfo } from '../hooks/useGameBuilds';
import { useLibraryGames } from '../hooks/useLibraryGames';
import { useVersioningProgress } from '../hooks/useVersioningProgress';
import { RefreshIcon } from '../ui/icons';
import { toast } from '../ui/toastStore';
import { formatDateDDMMYYYY } from '../util/dates';
import { ManualVersionEditor, LuaManifestRow, SpecificVersionGame } from './SpecificVersionModal';

export type VersionTab = 'manual' | 'auto';

export interface ApplyVersionReport {
  appliedPins: number;
  manifestsFound: number;
  manifestsMissing: string[];
  luaBackupPath: string | null;
}

interface ChangeVersionModalProps {
  game: SpecificVersionGame;
  initialRows: LuaManifestRow[];
  initialTab?: VersionTab;
  onClose: () => void;
}

const TAB_LABELS: Record<VersionTab, string> = {
  manual: 'Manual',
  auto: 'Auto',
};

/**
 * "Change Version" popup with two tabs:
 *  - Manual: the classic per-depot editor (unchanged behaviour);
 *  - Auto:   browse builds, filter favourites, enter a BuildID, apply it.
 */
const ChangeVersionModal = ({ game, initialRows, initialTab = 'manual', onClose }: ChangeVersionModalProps) => {
  const appId = Number(game.appId);
  const [activeTab, setActiveTab] = useState<VersionTab>(initialTab);

  return (
    <div className="modal-overlay">
      <div className="modal-container version-modal-container" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <span className="modal-title">
            Change Version: <strong style={{ color: '#ffffff' }}>{game.name}</strong> ({game.appId})
          </span>
          <button onClick={onClose} className="modal-close-btn">
            &times;
          </button>
        </div>

        <div className="modal-separator"></div>

        <div className="version-tabs" role="tablist">
          {(Object.keys(TAB_LABELS) as VersionTab[]).map((tab) => {
            // The Auto tab is broken after a Steam patch: keep it visible but
            // disabled, with the reason on a wrapper (Chromium/WebView2
            // suppress hover on disabled controls, so the title must live on
            // the wrapper — same pattern as LibraryGameActionsModal).
            if (tab === 'auto') {
              return (
                <span
                  key={tab}
                  className="version-tab-wrap"
                  style={{ flex: '1 1 0%', display: 'flex' }}
                  title="Broken after Steam patch"
                >
                  <button
                    role="tab"
                    aria-selected={activeTab === tab}
                    className={`version-tab${activeTab === tab ? ' active' : ''}`}
                    disabled={true}
                    style={{ flex: '1 1 0%' }}
                  >
                    {TAB_LABELS[tab]}
                  </button>
                  {/* Decorative: the disabled tab and the wrapper tooltip
                      already tell assistive tech why the tab is unavailable. */}
                  <span className="version-tab-badge" aria-hidden="true">
                    MAINTENANCE
                  </span>
                </span>
              );
            }
            return (
              <button
                key={tab}
                role="tab"
                aria-selected={activeTab === tab}
                className={`version-tab${activeTab === tab ? ' active' : ''}`}
                onClick={() => setActiveTab(tab)}
              >
                {TAB_LABELS[tab]}
              </button>
            );
          })}
        </div>

        <div className="modal-body version-modal-body">
          {activeTab === 'manual' && <ManualVersionEditor game={game} initialRows={initialRows} onClose={onClose} />}

          {activeTab === 'auto' && <AutoBuildsTab appId={appId} onClose={onClose} />}
        </div>
      </div>
    </div>
  );
};

export default ChangeVersionModal;

// Auto builds tab: Build ID input, saved-build filter, builds list, Open SteamDB / Apply Build.

interface AutoBuildsTabProps {
  appId: number;
  onClose: () => void;
}

const AutoBuildsTab = ({ appId, onClose }: AutoBuildsTabProps) => {
  const [buildIdInput, setBuildIdInput] = useState('');
  const [isRequesting, setIsRequesting] = useState(false);
  const acquisition = useAcquisitionState(appId);
  const isApplying = isRequesting || acquisition.isActive;
  const { builds, savedIds, loading, error, reload, toggleSaved } = useGameBuilds(appId);
  const [onlySaved, setOnlySaved] = useState(false);
  const [savingId, setSavingId] = useState<number | null>(null);
  const { loadInstalledGames } = useLibraryGames();
  // Live progress emitted by apply_game_version. Subscribed only while the
  // modal is applying.
  const liveProgress = useVersioningProgress(appId, isApplying);

  useModalDismiss(onClose, isApplying);

  // A refused bookmark or failed builds load comes back from the hook in `error`.
  React.useEffect(() => {
    if (error) {
      toast.error(error, { replaceKey: 'version-builds-error' });
    } else {
      toast.dismiss('version-builds-error');
    }
  }, [error]);

  const visibleBuilds = useMemo(() => {
    if (!onlySaved) return builds;
    return builds.filter((build) => savedIds.has(build.buildId));
  }, [builds, savedIds, onlySaved]);

  const parseBuildId = (raw: string): number => {
    const digits = raw.replace(/[^0-9]/g, '');
    return digits ? Number(digits) : 0;
  };

  const handleApply = async () => {
    if (isApplying) return;
    const buildId = parseBuildId(buildIdInput);
    if (!buildId) {
      toast.error('Enter a valid Build ID first.');
      return;
    }
    setIsRequesting(true);

    try {
      // The backend resolves the Steam path from settings: when unconfigured
      // the error comes from there, with the same message as before.
      const result = await invoke<ApplyVersionReport>('apply_game_version', {
        appId,
        buildId,
      });
      // The backend emits an invalidation as well; ask the shared cache to
      // rescan now so the Auto flow never depends on event delivery timing.
      loadInstalledGames();
      toast.success(`Build ${buildId} applied: ${result.appliedPins} manifest pin(s) written.`);
    } catch (err: unknown) {
      toast.error(toErrorMessage(err));
    } finally {
      setIsRequesting(false);
    }
  };

  const handleOpenSteamDb = async () => {
    try {
      // Auto flow is build-driven: open the patchnotes page (where each
      // published build is documented), not the per-depot page used by the
      // Manual editor.
      await invoke('open_steamdb_patchnotes', { appId });
    } catch (err: unknown) {
      toast.error(`Failed to open SteamDB: ${toErrorMessage(err)}`);
    }
  };

  const handleToggleSaved = async (build: BuildInfo) => {
    setSavingId(build.buildId);
    // `toggleSaved` never rejects: a refusal comes back in the hook's `error`.
    await toggleSaved(build);
    setSavingId(null);
  };

  return (
    <div className="version-tab-body">
      {/* Input row: Build ID input (with clear ×) + star filter + refresh */}
      <div className="version-auto-input-row">
        <div className="version-build-input-wrap">
          <input
            className="version-build-input"
            type="text"
            inputMode="numeric"
            placeholder="Build ID (es. 24701871)"
            value={buildIdInput}
            disabled={isApplying}
            onChange={(e) => setBuildIdInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !isApplying) {
                void handleApply();
              }
            }}
          />
          {buildIdInput.length > 0 && (
            <button
              type="button"
              className="version-build-clear"
              title="Clear Build ID"
              aria-label="Clear Build ID"
              onClick={() => setBuildIdInput('')}
            >
              &times;
            </button>
          )}
        </div>
        <button
          className={`version-star-filter-btn${onlySaved ? ' active' : ''}`}
          title={onlySaved ? 'Show all builds' : 'Show saved builds'}
          onClick={() => setOnlySaved(!onlySaved)}
          disabled={isApplying}
        >
          {onlySaved ? '★' : '☆'}
        </button>
        <button
          className="version-refresh-btn"
          title="Refresh builds"
          onClick={() => void reload()}
          disabled={isApplying}
        >
          <RefreshIcon size={15} />
        </button>
      </div>

      {/* Live progress bar — driven by acquisition://state & versioning://progress. */}
      {isApplying && (
        <div className="version-progress" role="status" aria-live="polite">
          <div className="version-progress-bar">
            <div
              className="version-progress-fill"
              style={{
                width: `${Math.max(5, Math.min(100, liveProgress?.step ?? acquisition.snapshot?.progress ?? 10))}%`,
              }}
            />
          </div>
          <div className="acquisition-progress-footer">
            <span className="version-progress-label">
              {liveProgress
                ? `Step ${liveProgress.step}/100 — ${liveProgress.message}`
                : acquisition.snapshot?.message || 'Applying build...'}
            </span>
            <button
              type="button"
              className="acquisition-cancel-btn"
              title="Cancel"
              aria-label="Cancel"
              disabled={!acquisition.canCancel}
              onClick={() => void acquisition.cancel()}
            >
              &times;
            </button>
          </div>
        </div>
      )}

      {/* Builds list */}
      {loading && <div className="version-builds-empty">Loading builds…</div>}

      {!loading && !error && visibleBuilds.length === 0 && (
        <div className="version-builds-empty">
          {onlySaved ? 'No saved builds yet — star one from the All list.' : 'No builds found.'}
        </div>
      )}

      {/* The list survives an error: a refused bookmark leaves the star on
          screen, so the user can try again without reopening the modal. */}
      {!loading && visibleBuilds.length > 0 && (
        <div className="version-build-list">
          {visibleBuilds.map((build) => (
            <div className="version-build-row" key={build.buildId}>
              <button
                className={`version-build-star${savedIds.has(build.buildId) ? ' saved' : ''}`}
                title={savedIds.has(build.buildId) ? 'Remove from saved builds' : 'Save this build'}
                onClick={() => void handleToggleSaved(build)}
                disabled={savingId === build.buildId}
              >
                {savedIds.has(build.buildId) ? '★' : '☆'}
              </button>
              <div className="version-build-main">
                <div className="version-build-title">{build.title || `Build ${build.buildId}`}</div>
                <div className="version-build-meta">
                  {build.date && <span className="version-build-date">{formatDateDDMMYYYY(build.date)}</span>}
                  <span className="version-build-bid">Build #{build.buildId}</span>
                </div>
              </div>
              <button
                className="panel-btn version-build-use"
                disabled={isApplying}
                onClick={() => {
                  setBuildIdInput(String(build.buildId));
                }}
              >
                Use
              </button>
            </div>
          ))}
        </div>
      )}

      {/* Action buttons */}
      <div className="version-actions">
        <button className="panel-btn" onClick={handleOpenSteamDb} disabled={isApplying}>
          Open SteamDB
        </button>
        <button
          className="panel-btn"
          onClick={() => void handleApply()}
          disabled={isApplying || !parseBuildId(buildIdInput)}
        >
          {isApplying ? 'Applying...' : 'Apply Build'}
        </button>
      </div>
    </div>
  );
};
