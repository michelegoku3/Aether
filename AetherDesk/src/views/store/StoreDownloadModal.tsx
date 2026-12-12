import type { AcquisitionSnapshot } from '../../constants/library';
import type { StoreGameResult } from '../../hooks/useStoreSearch';
import type { StoreDownloadSource } from './useStoreDownload';

interface StoreDownloadModalProps {
  game: StoreGameResult;
  source: StoreDownloadSource;
  showDepotBox?: boolean;
  luaToolsAvailable?: boolean;
  isDownloading: boolean;
  acquisitionState?: AcquisitionSnapshot | null;
  canCancel?: boolean;
  onCancel?: () => void;
  onSourceChange: (source: StoreDownloadSource) => void;
  onDownloadLatest: () => void;
  onDownloadSpecific: () => void;
  onClose: () => void;
}

export function StoreDownloadModal({
  game,
  source,
  showDepotBox = false,
  luaToolsAvailable,
  isDownloading,
  acquisitionState = null,
  canCancel = false,
  onCancel,
  onSourceChange,
  onDownloadLatest,
  onDownloadSpecific,
  onClose,
}: StoreDownloadModalProps) {
  const isLuaToolsAvailable = luaToolsAvailable ?? Boolean(game.has_luatools_manifest);
  return (
    <div className="modal-overlay" onClick={isDownloading ? undefined : onClose}>
      <div className="modal-container" onClick={(event) => event.stopPropagation()}>
        <div className="modal-header">
          <span className="modal-title">
            Download: <strong style={{ color: '#ffffff' }}>{game.name}</strong> ({game.appId})
          </span>
          <button
            onClick={onClose}
            className="modal-close-btn"
            disabled={isDownloading}
            style={{ opacity: isDownloading ? 0.3 : 1 }}
          >
            &times;
          </button>
        </div>
        <div className="modal-separator"></div>
        <div className="modal-body">
          <div className="source-box">
            <span className="source-label">Source:</span>
            <div className="source-buttons-row">
              <button
                disabled={isDownloading}
                onClick={() => onSourceChange('hubcap')}
                className={`source-btn ${source === 'hubcap' ? 'active' : ''}`}
              >
                Hubcap
                {game.has_manifest && (
                  <span className="source-available-dot" title="Available on Hubcap" aria-label="Available on Hubcap" />
                )}
              </button>
              <button
                disabled={isDownloading}
                onClick={() => onSourceChange('luatools')}
                className={`source-btn ${source === 'luatools' ? 'active' : ''}`}
              >
                LuaTools
                {isLuaToolsAvailable && (
                  <span
                    className="source-available-dot"
                    title="Available on LuaTools"
                    aria-label="Available on LuaTools"
                  />
                )}
              </button>
              {showDepotBox && (
                <button
                  disabled={isDownloading}
                  onClick={() => onSourceChange('depotbox')}
                  className={`source-btn ${source === 'depotbox' ? 'active' : ''}`}
                >
                  DepotBox
                </button>
              )}
              <button
                disabled={isDownloading}
                onClick={() => onSourceChange('ryuu')}
                className={`source-btn ${source === 'ryuu' ? 'active' : ''}`}
              >
                Ryuu
              </button>
            </div>
          </div>

          {isDownloading && (
            <div className="version-progress" role="status" aria-live="polite">
              <div className="acquisition-progress-header">
                <span className="version-progress-label">{acquisitionState?.message || 'Preparing download...'}</span>
                {onCancel && (
                  <button
                    type="button"
                    className="acquisition-cancel-btn"
                    title="Cancel download"
                    aria-label="Cancel download"
                    disabled={!canCancel}
                    onClick={onCancel}
                  >
                    &times;
                  </button>
                )}
              </div>
              <div className="version-progress-bar">
                <div
                  className="version-progress-fill"
                  style={{ width: `${Math.max(5, Math.min(100, acquisitionState?.progress ?? 10))}%` }}
                />
              </div>
            </div>
          )}

          <button onClick={onDownloadLatest} className="big-action-btn" disabled={isDownloading}>
            <div className="action-icon">⚡</div>
            <div className="action-info">
              <span className="action-title">Download Latest Version</span>
              <span className="action-desc">
                Downloads the most recent manifest files and decryption keys directly into Steam. This allows Steam to
                download and install the latest official release.
              </span>
            </div>
          </button>

          <button onClick={onDownloadSpecific} className="big-action-btn" disabled={isDownloading}>
            <div className="action-icon">📦</div>
            <div className="action-info">
              <span className="action-title">Download Specific Version</span>
              <span className="action-desc">
                Allows you to pick and download a specific historical version or downgrade release of the game by
                pinning custom Steam manifest IDs.
              </span>
            </div>
          </button>
        </div>
      </div>
    </div>
  );
}
