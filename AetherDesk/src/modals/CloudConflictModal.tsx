import { ModalShell } from '../ui/ModalShell';
import type { CloudConflictInfo, CloudConflictResolution } from '../types/cloud';

export interface CloudConflictModalProps {
  gameName?: string;
  conflict: CloudConflictInfo;
  busy?: boolean;
  onResolve: (resolution: CloudConflictResolution) => void;
  onClose: () => void;
}

function formatEpoch(epochSeconds: number): string {
  if (!epochSeconds) return 'Unknown time';
  return new Date(epochSeconds * 1000).toLocaleString();
}

export const CloudConflictModal = ({
  gameName,
  conflict,
  busy = false,
  onResolve,
  onClose,
}: CloudConflictModalProps) => (
  <ModalShell
    title={`Cloud Save Conflict${gameName ? ` — ${gameName}` : ''}`}
    onClose={onClose}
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

    <div className="uninstall-modal-actions">
      <button
        type="button"
        className="uninstall-btn uninstall-btn-danger"
        disabled={busy}
        onClick={() => onResolve('keepLocal')}
      >
        Keep local
      </button>
      <button
        type="button"
        className="uninstall-btn uninstall-btn-secondary"
        disabled={busy}
        onClick={() => onResolve('useRemote')}
      >
        Use remote
      </button>
    </div>
  </ModalShell>
);
