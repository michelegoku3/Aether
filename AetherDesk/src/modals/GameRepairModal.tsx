import type { LibraryActionGame } from './LibraryGameActionsModal';
import { useModalDismiss, useOverlayDismiss } from '../hooks/useModalDismiss';

interface GameRepairModalProps {
  game: LibraryActionGame;
  installed: boolean;
  installing: boolean;
  busy: boolean;
  onRepairManifests: () => void;
  onFixStuckUpdate: () => void;
  onClearDownloadStaging: () => void;
  onClose: () => void;
}

export const GameRepairModal = ({
  game,
  installed,
  installing,
  busy,
  onRepairManifests,
  onFixStuckUpdate,
  onClearDownloadStaging,
  onClose,
}: GameRepairModalProps) => {
  useModalDismiss(onClose, busy);
  const handleOverlayClick = useOverlayDismiss(onClose, busy);

  const fixUpdateBlocked = busy || !installed || installing;
  const clearStagingBlocked = busy || installing;

  return (
    <div className="modal-overlay" onClick={handleOverlayClick}>
      <div className="modal-container oc-container" onClick={(e) => e.stopPropagation()}>
        <div className="oc-header">
          <h3 className="oc-header-title">
            Repair: <strong style={{ color: '#ffffff' }}>{game.name}</strong> ({game.appId})
          </h3>
          <button type="button" className="oc-close" onClick={onClose} disabled={busy} aria-label="Close">
            ×
          </button>
        </div>

        <div className="oc-body">
          <div className="oc-grid">
            <button
              type="button"
              className={['online-choice-option', ...(busy ? ['online-choice-option--blocked'] : [])].join(' ')}
              onClick={onRepairManifests}
              disabled={busy}
            >
              <span className="repair-option__title">Repair Manifests</span>
              <span className="online-choice-option__hint">
                Restore from backup or regenerate missing pinned manifests in depotcache and repair InstalledDepots.
              </span>
            </button>

            <button
              type="button"
              className={['online-choice-option', ...(fixUpdateBlocked ? ['online-choice-option--blocked'] : [])].join(
                ' '
              )}
              onClick={onFixStuckUpdate}
              disabled={fixUpdateBlocked}
            >
              <span className="repair-option__title">Fix Stuck Update</span>
              <span className="online-choice-option__hint">
                Closes Steam if running and resets stuck update flags (TargetBuildID and StateFlags) so UPDATE appears
                on next start.
              </span>
            </button>

            <button
              type="button"
              className={[
                'online-choice-option',
                ...(clearStagingBlocked ? ['online-choice-option--blocked'] : []),
              ].join(' ')}
              onClick={onClearDownloadStaging}
              disabled={clearStagingBlocked}
            >
              <span className="repair-option__title">Clear Staging</span>
              <span className="online-choice-option__hint">
                Closes Steam if running and removes leftover downloading/temp staging files for this game without
                touching installed files.
              </span>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
