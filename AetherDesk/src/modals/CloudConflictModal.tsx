import { ModalShell } from '../ui/ModalShell';
import type { CloudConflictInfo, CloudConflictResolution, CloudTransferProgress } from '../types/cloud';

export interface CloudConflictModalProps {
  gameName?: string;
  conflict: CloudConflictInfo;
  busy?: boolean;
  progress?: CloudTransferProgress | null;
  resolvingChoice?: CloudConflictResolution | null;
  onResolve: (resolution: CloudConflictResolution) => void;
  onClose: () => void;
}

function formatEpoch(epochSeconds: number): string {
  if (!epochSeconds) return 'Unknown time';
  return new Date(epochSeconds * 1000).toLocaleString();
}

function formatRelativeEpoch(epochSeconds: number): string {
  if (!epochSeconds) return 'Unknown time';
  const deltaSecs = Math.max(0, Math.floor(Date.now() / 1000) - epochSeconds);
  if (deltaSecs < 60) return 'just now';
  if (deltaSecs < 3600) return `${Math.floor(deltaSecs / 60)}m ago`;
  if (deltaSecs < 86400) return `${Math.floor(deltaSecs / 3600)}h ago`;
  if (deltaSecs < 86400 * 30) return `${Math.floor(deltaSecs / 86400)}d ago`;
  return new Date(epochSeconds * 1000).toLocaleDateString();
}

function formatCompactBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }
  if (bytes >= 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`;
  }
  return `${bytes} B`;
}

function formatFileSummary(fileCount?: number | null, totalBytes?: number | null): string | null {
  const parts: string[] = [];
  if (typeof fileCount === 'number' && Number.isFinite(fileCount)) {
    parts.push(`${fileCount} ${fileCount === 1 ? 'file' : 'files'}`);
  }
  if (typeof totalBytes === 'number' && Number.isFinite(totalBytes)) {
    parts.push(formatCompactBytes(totalBytes));
  }
  return parts.length > 0 ? parts.join(' · ') : null;
}

function formatMegabytes(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function formatSpeed(bps: number): string {
  if (bps >= 1024 * 1024) {
    return `${(bps / (1024 * 1024)).toFixed(1)} MB/s`;
  }
  if (bps >= 1024) {
    return `${(bps / 1024).toFixed(0)} KB/s`;
  }
  return `${bps} B/s`;
}

export const CloudConflictModal = ({
  gameName,
  conflict,
  busy = false,
  progress = null,
  resolvingChoice = null,
  onResolve,
  onClose,
}: CloudConflictModalProps) => {
  const hasDeterminateProgress = Boolean(progress && progress.totalBytes > 0);
  const progressPct =
    hasDeterminateProgress && progress
      ? Math.min(100, Math.round((progress.transferredBytes / progress.totalBytes) * 100))
      : null;

  const statusLabel =
    resolvingChoice === 'keepLocal'
      ? 'Keeping local saves…'
      : resolvingChoice === 'useRemote'
        ? 'Restoring remote saves…'
        : 'Resolving conflict…';

  return (
    <ModalShell
      title={
        gameName ? (
          <>
            Sync Conflict: <strong style={{ color: '#ffffff' }}>{gameName}</strong> ({conflict.appId})
          </>
        ) : (
          <>
            Sync Conflict: <strong style={{ color: '#ffffff' }}>App {conflict.appId}</strong>
          </>
        )
      }
      onClose={() => {
        if (!busy) onClose();
      }}
      closeDisabled={busy}
      containerClassName="uninstall-modal"
      bodyClassName="uninstall-modal-body"
    >
      <p className="backup-modal-lead">
        Cloud saves for App {conflict.appId} diverged between this PC and the remote backup. Choose which copy to keep.
      </p>

      <div className="cloud-conflict-compare">
        <div className="cloud-conflict-card">
          <strong>This PC ({conflict.localMachineName?.trim() || conflict.localMachineId})</strong>
          <div title={formatEpoch(conflict.localUpdatedAt)}>
            Updated: {formatRelativeEpoch(conflict.localUpdatedAt)}
          </div>
          {formatFileSummary(conflict.localFileCount, conflict.localTotalBytes) && (
            <div className="cloud-conflict-stats">
              {formatFileSummary(conflict.localFileCount, conflict.localTotalBytes)}
            </div>
          )}
          <div className="cloud-conflict-hash">Hash: {conflict.localSha256.slice(0, 12)}</div>
        </div>
        <div className="cloud-conflict-card">
          <strong>Cloud ({conflict.remoteMachineName?.trim() || conflict.remoteMachineId})</strong>
          <div title={formatEpoch(conflict.remoteUpdatedAt)}>
            Updated: {formatRelativeEpoch(conflict.remoteUpdatedAt)}
          </div>
          {formatFileSummary(conflict.remoteFileCount, conflict.remoteTotalBytes) && (
            <div className="cloud-conflict-stats">
              {formatFileSummary(conflict.remoteFileCount, conflict.remoteTotalBytes)}
            </div>
          )}
          <div className="cloud-conflict-hash">Hash: {conflict.remoteSha256.slice(0, 12)}</div>
        </div>
      </div>

      {busy && (
        <div className="backup-progress-panel cloud-conflict-progress" role="status" aria-live="polite">
          <div className="backup-progress-header">
            <span>{progressPct !== null ? `${statusLabel} (${progressPct}%)` : statusLabel}</span>
            {hasDeterminateProgress && progress && (
              <span>
                {formatMegabytes(progress.transferredBytes)} / {formatMegabytes(progress.totalBytes)}
                {progress.speedBps > 0 ? ` · ${formatSpeed(progress.speedBps)}` : ''}
              </span>
            )}
          </div>
          {progress?.currentFile && (
            <div className="backup-progress-file" title={progress.currentFile}>
              {progress.currentFile}
            </div>
          )}
          <div
            className="tool-install-progress-track"
            role="progressbar"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={progressPct ?? undefined}
          >
            <div
              className={`tool-install-progress-bar${progressPct === null ? ' tool-install-progress-bar--indeterminate' : ''}`}
              style={progressPct !== null ? { width: `${progressPct}%` } : undefined}
            />
          </div>
        </div>
      )}

      <div className="uninstall-modal-actions">
        <button
          type="button"
          className="uninstall-btn uninstall-btn-danger"
          disabled={busy}
          onClick={() => onResolve('keepLocal')}
        >
          {busy && resolvingChoice === 'keepLocal' ? 'Keeping local…' : 'Keep local'}
        </button>
        <button
          type="button"
          className="uninstall-btn uninstall-btn-secondary"
          disabled={busy}
          onClick={() => onResolve('useRemote')}
        >
          {busy && resolvingChoice === 'useRemote' ? 'Restoring remote…' : 'Use remote'}
        </button>
      </div>
    </ModalShell>
  );
};
