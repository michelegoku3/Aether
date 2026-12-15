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
      title={`Cloud Save Conflict${gameName ? ` — ${gameName}` : ''}`}
      onClose={() => {
        if (!busy) onClose();
      }}
      closeDisabled={busy}
      containerClassName="uninstall-modal"
      bodyClassName="uninstall-modal-body"
    >
      <p className="uninstall-modal-lead">
        Cloud saves for App {conflict.appId} diverged between this PC and the remote backup. Choose which copy to keep.
      </p>

      <div className="cloud-conflict-compare">
        <div className="cloud-conflict-card">
          <strong>This PC ({conflict.localMachineId})</strong>
          <div>Updated: {formatEpoch(conflict.localUpdatedAt)}</div>
          <div>Hash: {conflict.localSha256.slice(0, 12)}</div>
        </div>
        <div className="cloud-conflict-card">
          <strong>Cloud ({conflict.remoteMachineId})</strong>
          <div>Updated: {formatEpoch(conflict.remoteUpdatedAt)}</div>
          <div>Hash: {conflict.remoteSha256.slice(0, 12)}</div>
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
