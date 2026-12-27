import { useCloudTransferProgress } from '../../hooks/useCloudSaves';
import { formatMegabytes, formatSpeed } from '../../util/format';
import type { CloudSyncBatchProgress } from '../../types/cloud';

interface BackupProgressBarProps {
  batchProgress: CloudSyncBatchProgress | null;
  activeAppId: number | null;
}

export function BackupProgressBar({ batchProgress, activeAppId }: BackupProgressBarProps) {
  const activeTransfer = useCloudTransferProgress();
  return (
    <div className="backup-progress-panel">
      <div className="backup-progress-header">
        <span>
          {batchProgress
            ? `Syncing ${batchProgress.completed}/${batchProgress.total}` +
              (batchProgress.currentAppId ? ` — App ${batchProgress.currentAppId}` : '') +
              ` · ${batchProgress.currentStage}`
            : activeAppId
              ? `Syncing App ${activeAppId}...`
              : 'Syncing to cloud...'}
        </span>
        <span className="backup-progress-stats">
          {activeTransfer && activeTransfer.totalBytes > 0
            ? `${formatMegabytes(activeTransfer.transferredBytes)} / ${formatMegabytes(activeTransfer.totalBytes)}${
                activeTransfer.speedBps > 0 ? ` · ${formatSpeed(activeTransfer.speedBps)}` : ''
              }`
            : '\u00A0'}
        </span>
      </div>
      <div className="tool-install-progress-track">
        <div
          className="tool-install-progress-bar"
          style={{
            width: `${
              activeTransfer && activeTransfer.totalBytes > 0
                ? Math.min(100, Math.round((activeTransfer.transferredBytes / activeTransfer.totalBytes) * 100))
                : batchProgress && batchProgress.total > 0
                  ? Math.min(100, Math.round((batchProgress.completed / batchProgress.total) * 100))
                  : 0
            }%`,
          }}
        />
      </div>
    </div>
  );
}
