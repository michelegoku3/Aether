import { CloudConflictModal } from '../../modals/CloudConflictModal';
import { ExternalToolInstallModal } from '../../modals/ExternalToolInstallModal';
import { SteamCloseConfirmModal } from '../../modals/SteamCloseConfirmModal';
import { ModalShell } from '../../ui/ModalShell';
import { FolderIcon } from '../../ui/icons';
import { formatKilobytes } from '../../util/format';
import type { ExternalToolStatus } from '../../types/externalTools';
import type {
  BackupGameEntry,
  CloudConflictInfo,
  CloudConflictResolution,
  CloudStatusSnapshot,
  CloudSyncScopeOverride,
  RemoteAppStatus,
  SafetyBackupInfo,
  SyncRunResult,
} from '../../types/cloud';
import { useCloudTransferProgress, type UseCloudSavesResult } from '../../hooks/useCloudSaves';
import { formatTimestamp, saveSourceMeta } from './backupFormat';

function ConnectedCloudConflictModal({
  gameName,
  conflict,
  busy,
  resolvingChoice,
  onResolve,
  onClose,
}: {
  gameName: string | undefined;
  conflict: CloudConflictInfo;
  busy: boolean;
  resolvingChoice: CloudConflictResolution | null;
  onResolve: (resolution: CloudConflictResolution) => void;
  onClose: () => void;
}) {
  const progress = useCloudTransferProgress();
  return (
    <CloudConflictModal
      gameName={gameName}
      conflict={conflict}
      busy={busy}
      progress={progress}
      resolvingChoice={resolvingChoice}
      onResolve={onResolve}
      onClose={onClose}
    />
  );
}

interface BackupModalsProps {
  toolInstallTarget: ExternalToolStatus | null;
  setToolInstallTarget: (value: ExternalToolStatus | null) => void;
  handleToolInstalled: () => Promise<void>;
  pathsModalGame: BackupGameEntry | null;
  setPathsModalGame: (value: BackupGameEntry | null) => void;
  draftCustomPath: string;
  setDraftCustomPath: (value: string) => void;
  savingPaths: boolean;
  handlePickCustomFolder: () => Promise<void>;
  handleSaveCustomPaths: () => Promise<void>;
  safetyModalGame: BackupGameEntry | null;
  setSafetyModalGame: (value: BackupGameEntry | null) => void;
  loadingSafety: boolean;
  safetySnapshots: SafetyBackupInfo[];
  handleRestoreSafetySnapshot: (snapshotId: string) => Promise<void>;
  excludeModalGame: BackupGameEntry | null;
  setExcludeModalGame: (value: BackupGameEntry | null) => void;
  updatingExcluded: boolean;
  cloudReady: boolean;
  deleteExcludedBackup: boolean;
  setDeleteExcludedBackup: (value: boolean) => void;
  handleConfirmExclude: () => Promise<void>;
  cloudBusy: boolean;
  remoteStatusByApp: Record<number, RemoteAppStatus>;
  conflict: CloudConflictInfo | null;
  conflictGameName: string | undefined;
  resolvingConflictChoice: CloudConflictResolution | null;
  resolveConflict: (resolution: CloudConflictResolution) => Promise<SyncRunResult | null>;
  dismissConflict: () => void;
  pendingSteamClose: UseCloudSavesResult['pendingSteamClose'];
  confirmSteamClose: () => Promise<void>;
  confirmRestoreSavesOnly: (fallbackScope?: CloudSyncScopeOverride) => Promise<void>;
  cancelSteamClose: () => void;
  cloudIncludeSaves: boolean;
  activeScope: CloudSyncScopeOverride;
  refreshEverything: () => Promise<CloudStatusSnapshot | null>;
}

export function BackupModals({
  toolInstallTarget,
  setToolInstallTarget,
  handleToolInstalled,
  pathsModalGame,
  setPathsModalGame,
  draftCustomPath,
  setDraftCustomPath,
  savingPaths,
  handlePickCustomFolder,
  handleSaveCustomPaths,
  safetyModalGame,
  setSafetyModalGame,
  loadingSafety,
  safetySnapshots,
  handleRestoreSafetySnapshot,
  excludeModalGame,
  setExcludeModalGame,
  updatingExcluded,
  cloudReady,
  deleteExcludedBackup,
  setDeleteExcludedBackup,
  handleConfirmExclude,
  cloudBusy,
  remoteStatusByApp,
  conflict,
  conflictGameName,
  resolvingConflictChoice,
  resolveConflict,
  dismissConflict,
  pendingSteamClose,
  confirmSteamClose,
  confirmRestoreSavesOnly,
  cancelSteamClose,
  cloudIncludeSaves,
  activeScope,
  refreshEverything,
}: BackupModalsProps) {
  return (
    <>
      {/* External Tool Install Gate Modal */}
      {toolInstallTarget && (
        <ExternalToolInstallModal
          key={toolInstallTarget.toolId}
          status={toolInstallTarget}
          onInstalled={() => void handleToolInstalled()}
          onCancel={() => setToolInstallTarget(null)}
        />
      )}

      {/* Custom Save Path Modal */}
      {pathsModalGame && (
        <ModalShell
          title={`Save Path: ${pathsModalGame.name}`}
          onClose={() => setPathsModalGame(null)}
          containerClassName="uninstall-modal"
          bodyClassName="uninstall-modal-body"
        >
          <p className="backup-modal-lead">
            Override automatic save detection with a custom folder. Leave empty to use automatic detection.
          </p>

          {pathsModalGame.saveSource !== 'custom' && pathsModalGame.resolvedPaths.length > 0 && (
            <div className="backup-paths-auto-note">
              <span>Auto-detected ({saveSourceMeta(pathsModalGame.saveSource).label}):</span>
              <ul>
                {pathsModalGame.resolvedPaths.map((p) => (
                  <li key={p}>{p}</li>
                ))}
              </ul>
            </div>
          )}

          <div className="settings-input-wrap backup-path-field">
            <input
              type="text"
              aria-label="Custom save path"
              className="settings-input"
              placeholder={pathsModalGame.resolvedPaths[0] ?? 'C:/Users/.../AppData/LocalLow/Studio/Game'}
              value={draftCustomPath}
              onChange={(e) => setDraftCustomPath(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  void handleSaveCustomPaths();
                }
              }}
            />
            <button
              type="button"
              className="settings-input-eye"
              title="Browse for save folder"
              aria-label="Browse for save folder"
              onClick={() => void handlePickCustomFolder()}
            >
              <FolderIcon size={16} />
            </button>
          </div>

          <div className="uninstall-modal-actions">
            <button
              type="button"
              className="uninstall-btn uninstall-btn-primary"
              disabled={savingPaths}
              onClick={() => void handleSaveCustomPaths()}
            >
              {savingPaths ? 'Saving...' : 'Save'}
            </button>
            <button
              type="button"
              className="uninstall-btn uninstall-btn-secondary"
              disabled={savingPaths}
              onClick={() => setPathsModalGame(null)}
            >
              Cancel
            </button>
          </div>
        </ModalShell>
      )}

      {/* Safety Backups Modal */}
      {safetyModalGame && (
        <ModalShell
          title={`Safety Backups: ${safetyModalGame.name}`}
          onClose={() => setSafetyModalGame(null)}
          containerClassName="uninstall-modal"
          bodyClassName="uninstall-modal-body"
        >
          <p className="backup-modal-lead">
            Local snapshots captured automatically before each cloud restore for {safetyModalGame.name}.
          </p>
          {loadingSafety ? (
            <div className="backup-empty-state">Loading safety backups...</div>
          ) : safetySnapshots.length === 0 ? (
            <div className="backup-empty-state">No local safety backups found for this game.</div>
          ) : (
            <ul className="backup-paths-list">
              {safetySnapshots.map((snap) => (
                <li key={snap.snapshotId} className="backup-paths-item">
                  <span>
                    {formatTimestamp(snap.createdAt)} · {formatKilobytes(snap.sizeBytes)}
                  </span>
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-ghost"
                    disabled={cloudBusy}
                    onClick={() => void handleRestoreSafetySnapshot(snap.snapshotId)}
                  >
                    Restore
                  </button>
                </li>
              ))}
            </ul>
          )}
          <div className="uninstall-modal-actions">
            <button
              type="button"
              className="uninstall-btn uninstall-btn-secondary"
              onClick={() => setSafetyModalGame(null)}
            >
              Close
            </button>
          </div>
        </ModalShell>
      )}

      {/* Exclude Game Modal */}
      {excludeModalGame && (
        <ModalShell
          title={`Exclude: ${excludeModalGame.name}`}
          onClose={() => {
            if (!updatingExcluded) setExcludeModalGame(null);
          }}
          closeDisabled={updatingExcluded}
          containerClassName="uninstall-modal"
          bodyClassName="uninstall-modal-body"
        >
          <p className="backup-modal-lead">
            {excludeModalGame.name} will be ignored by {cloudReady ? 'Sync All' : 'Backup All'} and automatic backups on
            game exit. You can include it again at any time.
          </p>
          {((excludeModalGame.localBackupBytes ?? 0) > 0 ||
            Boolean(remoteStatusByApp[excludeModalGame.appId]?.remoteSha256)) && (
            <label className="backup-exclude-delete-check">
              <span>
                Also delete existing save backup for this game{cloudReady ? ' (local and cloud)' : ' (local)'}
              </span>
              <input
                type="checkbox"
                checked={deleteExcludedBackup}
                disabled={updatingExcluded}
                onChange={(e) => setDeleteExcludedBackup(e.target.checked)}
              />
            </label>
          )}
          <div className="uninstall-modal-actions">
            <button
              type="button"
              className="uninstall-btn uninstall-btn-danger"
              disabled={updatingExcluded}
              onClick={() => void handleConfirmExclude()}
            >
              {updatingExcluded ? 'Excluding...' : 'Exclude'}
            </button>
            <button
              type="button"
              className="uninstall-btn uninstall-btn-secondary"
              disabled={updatingExcluded}
              onClick={() => setExcludeModalGame(null)}
            >
              Cancel
            </button>
          </div>
        </ModalShell>
      )}

      {/* Conflict Resolution Modal */}
      {conflict && (
        <ConnectedCloudConflictModal
          gameName={conflictGameName}
          conflict={conflict}
          busy={cloudBusy}
          resolvingChoice={resolvingConflictChoice}
          onResolve={(resolution) => {
            void resolveConflict(resolution).then(() => refreshEverything());
          }}
          onClose={dismissConflict}
        />
      )}

      {/* Steam Close Confirmation Modal */}
      {pendingSteamClose && (
        <SteamCloseConfirmModal
          onConfirm={() => {
            void confirmSteamClose().then(() => refreshEverything());
          }}
          secondaryAction={
            pendingSteamClose.kind !== 'safety' && cloudIncludeSaves
              ? {
                  label: 'Restore saves only',
                  onClick: () => {
                    void confirmRestoreSavesOnly(activeScope).then(() => refreshEverything());
                  },
                }
              : null
          }
          onCancel={cancelSteamClose}
        />
      )}
    </>
  );
}
