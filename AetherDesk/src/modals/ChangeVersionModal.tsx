import { useCallback, useState } from 'react';
import { ManualVersionEditor, LuaManifestRow, SpecificVersionGame } from './SpecificVersionModal';

interface ChangeVersionModalProps {
  game: SpecificVersionGame;
  initialRows: LuaManifestRow[];
  onClose: () => void;
}

/**
 * "Change Version" popup: hosts the per-depot manual manifest editor directly.
 */
const ChangeVersionModal = ({ game, initialRows, onClose }: ChangeVersionModalProps) => {
  const [isBusy, setIsBusy] = useState(false);

  const handleClose = useCallback(() => {
    if (isBusy) return;
    onClose();
  }, [isBusy, onClose]);

  return (
    <div className="modal-overlay">
      <div className="modal-container version-modal-container" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <span className="modal-title">
            Change Version: <strong style={{ color: '#ffffff' }}>{game.name}</strong> ({game.appId})
          </span>
          <button type="button" onClick={handleClose} disabled={isBusy} className="modal-close-btn" aria-label="Close">
            &times;
          </button>
        </div>

        <div className="modal-separator"></div>

        <div className="modal-body">
          <ManualVersionEditor game={game} initialRows={initialRows} onClose={handleClose} onBusyChange={setIsBusy} />
        </div>
      </div>
    </div>
  );
};

export default ChangeVersionModal;
