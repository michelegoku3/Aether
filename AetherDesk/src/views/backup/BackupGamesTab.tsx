import { memo, useEffect, useMemo, useState, type Dispatch, type SetStateAction } from 'react';
import { RefreshIcon } from '../../ui/icons';
import { formatKilobytes } from '../../util/format';
import type {
  BackupGameEntry,
  CloudSyncBatchProgress,
  CloudSyncStatus,
  CloudTransferProgress,
  RemoteAppStatus,
} from '../../types/cloud';
import {
  buildBackupThumbCandidates,
  cloudStatusPillMeta,
  formatRelativeTime,
  formatRemoteMetaSubtitle,
  formatTimestamp,
  gamesFilterLabel,
  nextGamesFilter,
  saveSourceMeta,
  type GamesFilter,
} from './backupFormat';
import { BackupProgressBar } from './BackupProgressBar';

const BackupGameThumb = memo(function BackupGameThumb({
  appId,
  imageUrl,
}: {
  appId: number;
  imageUrl?: string | null;
}) {
  const candidates = useMemo(() => buildBackupThumbCandidates(appId, imageUrl), [appId, imageUrl]);
  const [candidateIndex, setCandidateIndex] = useState(0);

  useEffect(() => {
    setCandidateIndex(0);
  }, [appId, imageUrl]);

  const currentSrc = candidates[candidateIndex];
  if (!currentSrc) {
    return <div className="dlc-row-thumb dlc-row-thumb--empty">GAME</div>;
  }

  return (
    <img
      className="dlc-row-thumb"
      src={currentSrc}
      alt=""
      loading="lazy"
      onError={() => setCandidateIndex((prev) => prev + 1)}
    />
  );
});

interface BackupGamesTabProps {
  anySyncBusy: boolean;
  batchProgress: CloudSyncBatchProgress | null;
  activeTransfer: CloudTransferProgress | null;
  activeAppId: number | null;
  searchQuery: string;
  setSearchQuery: (value: string) => void;
  gamesFilter: GamesFilter;
  setGamesFilter: (updater: (prev: GamesFilter) => GamesFilter) => void;
  conflictCount: number;
  cancellingSync: boolean;
  authorizing: boolean;
  toolsReady: boolean;
  cloudReady: boolean;
  loadingGames: boolean;
  checkingCloud: boolean;
  allGames: BackupGameEntry[];
  filteredGames: BackupGameEntry[];
  totalLocalBackupBytes: number;
  remoteStatusByApp: Record<number, RemoteAppStatus>;
  openMenuAppId: number | null;
  setOpenMenuAppId: Dispatch<SetStateAction<number | null>>;
  updatingExcluded: boolean;
  handleCancelSync: () => Promise<void>;
  handleSyncAll: () => Promise<void>;
  refreshGames: () => Promise<void>;
  refreshRemoteStatus: () => Promise<Record<number, RemoteAppStatus>>;
  handleIncludeGame: (entry: BackupGameEntry) => Promise<void>;
  openConflict: (info: NonNullable<BackupGameEntry['pendingConflict']>) => void;
  handleGameSmartSync: (entry: BackupGameEntry) => Promise<void>;
  openExcludeModal: (entry: BackupGameEntry) => void;
  handleGameBackup: (entry: BackupGameEntry) => Promise<void>;
  handleGameRestore: (entry: BackupGameEntry) => Promise<void>;
  handleOpenSaveFolder: (entry: BackupGameEntry) => Promise<void>;
  openSafetyModal: (entry: BackupGameEntry) => Promise<void>;
  openPathsModal: (entry: BackupGameEntry) => void;
}

export function BackupGamesTab({
  anySyncBusy,
  batchProgress,
  activeTransfer,
  activeAppId,
  searchQuery,
  setSearchQuery,
  gamesFilter,
  setGamesFilter,
  conflictCount,
  cancellingSync,
  authorizing,
  toolsReady,
  cloudReady,
  loadingGames,
  checkingCloud,
  allGames,
  filteredGames,
  totalLocalBackupBytes,
  remoteStatusByApp,
  openMenuAppId,
  setOpenMenuAppId,
  updatingExcluded,
  handleCancelSync,
  handleSyncAll,
  refreshGames,
  refreshRemoteStatus,
  handleIncludeGame,
  openConflict,
  handleGameSmartSync,
  openExcludeModal,
  handleGameBackup,
  handleGameRestore,
  handleOpenSaveFolder,
  openSafetyModal,
  openPathsModal,
}: BackupGamesTabProps) {
  return (
    <div className="backup-games-panel">
      {anySyncBusy && (
        <BackupProgressBar batchProgress={batchProgress} activeAppId={activeAppId} activeTransfer={activeTransfer} />
      )}

      <div className="dlc-toolbar backup-games-toolbar">
        <input
          type="text"
          aria-label="Search backup games"
          className="dlc-search-input"
          placeholder="Search games by name or App ID..."
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
        />
        <button
          type="button"
          aria-label={`Filter: ${gamesFilterLabel(gamesFilter, conflictCount)}`}
          title={`Filter: ${gamesFilterLabel(gamesFilter, conflictCount)} (click to cycle)`}
          className={`dlc-toolbar-btn backup-toolbar-fixed-btn${
            gamesFilter !== 'all' ? ' dlc-toolbar-btn--active' : ''
          }`}
          onClick={() => setGamesFilter((prev) => nextGamesFilter(prev))}
        >
          {gamesFilterLabel(gamesFilter, conflictCount)}
        </button>
        {anySyncBusy ? (
          <button
            type="button"
            className="dlc-btn dlc-btn-danger backup-toolbar-primary backup-toolbar-fixed-btn"
            disabled={cancellingSync}
            onClick={() => void handleCancelSync()}
          >
            {cancellingSync ? 'Cancelling...' : 'Cancel'}
          </button>
        ) : (
          <button
            type="button"
            className="dlc-btn dlc-btn-primary backup-toolbar-primary backup-toolbar-fixed-btn"
            disabled={anySyncBusy || authorizing || !toolsReady}
            onClick={() => void handleSyncAll()}
          >
            {cloudReady ? 'Sync All' : 'Backup All'}
          </button>
        )}
        <button
          type="button"
          className="dlc-toolbar-icon-btn"
          title={cloudReady ? 'Refresh games and check cloud' : 'Refresh'}
          aria-label="Refresh"
          disabled={loadingGames || checkingCloud}
          onClick={() => {
            void refreshGames();
            if (cloudReady && !anySyncBusy) {
              void refreshRemoteStatus();
            }
          }}
        >
          <RefreshIcon size={15} />
        </button>
      </div>

      <div className="backup-section-header-row">
        <span className="backup-section-header-spacer" aria-hidden="true" />
        <h4 className="ach-section-header dlc-section-header">MANAGED GAMES ({filteredGames.length})</h4>
        <span className="backup-total-size">
          {totalLocalBackupBytes > 0 ? `Local backups: ${formatKilobytes(totalLocalBackupBytes)}` : ''}
        </span>
      </div>

      {filteredGames.length === 0 ? (
        <div className="dlc-modal-center dlc-list-empty">
          <p className="dlc-modal-muted">
            {allGames.length === 0
              ? 'No managed games found in Steam yet.'
              : 'No games match the current search or filter.'}
          </p>
        </div>
      ) : (
        <div className="dlc-list backup-games-list">
          {filteredGames.map((entry) => {
            const remoteStatus = remoteStatusByApp[entry.appId];
            const isCloudOnly = !entry.hasLocalLua && Boolean(remoteStatus);
            const badge = isCloudOnly
              ? { label: 'Cloud only', className: 'backup-source-badge backup-source-badge--steam' }
              : saveSourceMeta(entry.saveSource);
            const effectiveStatus: CloudSyncStatus = entry.pendingConflict
              ? 'conflict'
              : (remoteStatus?.status ?? 'unknown');
            const hasRemoteRecord = Boolean(remoteStatus?.remoteUpdatedAt);
            const statusPill = cloudStatusPillMeta(effectiveStatus, hasRemoteRecord);
            const remoteSubtitle = remoteStatus ? formatRemoteMetaSubtitle(remoteStatus) : null;
            const isRowBusy = activeAppId === entry.appId;
            const isMenuOpen = openMenuAppId === entry.appId;
            const pathsTooltip = entry.resolvedPaths.length > 0 ? entry.resolvedPaths.join('\n') : undefined;

            const primaryLabel = isRowBusy
              ? 'Working...'
              : !cloudReady
                ? 'Backup'
                : effectiveStatus === 'cloudNewer'
                  ? 'Restore ↓'
                  : effectiveStatus === 'localOnly'
                    ? 'Backup ↑'
                    : 'Sync';

            const isExcluded = Boolean(entry.excluded);
            return (
              <div
                className={`dlc-row backup-game-row${isExcluded ? ' backup-game-row--excluded' : ''}`}
                key={entry.appId}
              >
                <BackupGameThumb appId={entry.appId} imageUrl={entry.imageUrl} />
                <div className="dlc-row-info">
                  <div className="dlc-row-title">{entry.name}</div>
                  <div className="dlc-row-sub">
                    <span>{entry.appId}</span>
                    <span>·</span>
                    {isExcluded ? (
                      <span>Excluded from automatic and batch backups</span>
                    ) : (
                      <>
                        {typeof entry.localBackupBytes === 'number' && entry.localBackupBytes > 0 && (
                          <>
                            <span>Local {formatKilobytes(entry.localBackupBytes)}</span>
                            <span>·</span>
                          </>
                        )}
                        {remoteSubtitle ? (
                          <span
                            title={
                              remoteStatus?.remoteUpdatedAt ? formatTimestamp(remoteStatus.remoteUpdatedAt) : undefined
                            }
                          >
                            {remoteSubtitle}
                          </span>
                        ) : (
                          <span>
                            {entry.lastSyncedAt
                              ? `Last ${entry.lastDirection ?? 'sync'}: ${formatTimestamp(entry.lastSyncedAt)}`
                              : entry.localBackupUpdatedAt
                                ? `Local backup: ${formatRelativeTime(entry.localBackupUpdatedAt)}`
                                : 'Never synced'}
                          </span>
                        )}
                      </>
                    )}
                  </div>
                </div>

                <div className="dlc-row-badges backup-row-badges">
                  {isExcluded ? (
                    <span className="dlc-status-pill dlc-status-pill--disabled">Excluded</span>
                  ) : (
                    <>
                      <span className={badge.className} title={pathsTooltip}>
                        {badge.label}
                      </span>
                      {statusPill && <span className={statusPill.className}>{statusPill.label}</span>}
                    </>
                  )}
                </div>

                <div className="backup-game-actions">
                  {isExcluded ? (
                    <button
                      type="button"
                      className="dlc-btn dlc-btn-ghost backup-row-action-btn"
                      disabled={anySyncBusy || updatingExcluded}
                      onClick={() => void handleIncludeGame(entry)}
                    >
                      Include
                    </button>
                  ) : entry.pendingConflict ? (
                    <button
                      type="button"
                      className="dlc-btn dlc-btn-danger backup-row-action-btn"
                      disabled={anySyncBusy}
                      onClick={() => openConflict(entry.pendingConflict!)}
                    >
                      Resolve !
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="dlc-btn dlc-btn-primary backup-row-action-btn"
                      disabled={anySyncBusy || !toolsReady}
                      onClick={() => void handleGameSmartSync(entry)}
                    >
                      {primaryLabel}
                    </button>
                  )}
                  <div className="backup-overflow-wrap">
                    <button
                      type="button"
                      className="dlc-toolbar-icon-btn backup-overflow-trigger"
                      aria-label={`More actions for ${entry.name}`}
                      aria-haspopup="menu"
                      aria-expanded={isMenuOpen}
                      disabled={anySyncBusy}
                      onClick={() => setOpenMenuAppId((prev) => (prev === entry.appId ? null : entry.appId))}
                    >
                      ⋯
                    </button>
                    {isMenuOpen && (
                      <div className="backup-overflow-menu" role="menu">
                        {!isExcluded && (
                          <button
                            type="button"
                            role="menuitem"
                            className="backup-overflow-item"
                            disabled={anySyncBusy || updatingExcluded}
                            onClick={() => {
                              setOpenMenuAppId(null);
                              openExcludeModal(entry);
                            }}
                          >
                            Exclude
                          </button>
                        )}
                        <button
                          type="button"
                          role="menuitem"
                          className="backup-overflow-item"
                          disabled={anySyncBusy || !toolsReady || isExcluded}
                          onClick={() => {
                            setOpenMenuAppId(null);
                            void handleGameBackup(entry);
                          }}
                        >
                          Force Backup
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          className="backup-overflow-item"
                          disabled={anySyncBusy || !toolsReady || isExcluded}
                          onClick={() => {
                            setOpenMenuAppId(null);
                            void handleGameRestore(entry);
                          }}
                        >
                          Force Restore
                        </button>
                        {isExcluded && (
                          <button
                            type="button"
                            role="menuitem"
                            className="backup-overflow-item"
                            disabled={anySyncBusy || updatingExcluded}
                            onClick={() => {
                              setOpenMenuAppId(null);
                              void handleIncludeGame(entry);
                            }}
                          >
                            Include
                          </button>
                        )}
                        <button
                          type="button"
                          role="menuitem"
                          className="backup-overflow-item"
                          disabled={anySyncBusy || entry.resolvedPaths.length === 0}
                          onClick={() => {
                            setOpenMenuAppId(null);
                            void handleOpenSaveFolder(entry);
                          }}
                        >
                          Open Folder
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          className="backup-overflow-item"
                          disabled={anySyncBusy}
                          onClick={() => {
                            setOpenMenuAppId(null);
                            void openSafetyModal(entry);
                          }}
                        >
                          Safety Backups
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          className="backup-overflow-item"
                          disabled={anySyncBusy}
                          onClick={() => {
                            setOpenMenuAppId(null);
                            openPathsModal(entry);
                          }}
                        >
                          Save Path
                        </button>
                      </div>
                    )}
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
