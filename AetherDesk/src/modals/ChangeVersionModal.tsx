import { ManualVersionEditor, LuaManifestRow, SpecificVersionGame } from './SpecificVersionModal';

interface ChangeVersionModalProps {
  game: SpecificVersionGame;
  initialRows: LuaManifestRow[];
  onClose: () => void;
}

/**
 * "Change Version" popup: hosts the per-depot manual manifest editor directly.
 */
const ChangeVersionModal = ({ game, initialRows, onClose }: ChangeVersionModalProps) => (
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

      <div className="modal-body">
        <ManualVersionEditor game={game} initialRows={initialRows} onClose={onClose} />
      </div>
    </div>
  </div>
);

export default ChangeVersionModal;
