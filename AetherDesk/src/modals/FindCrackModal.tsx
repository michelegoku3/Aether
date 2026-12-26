import React from 'react';
import { useModalDismiss } from '../hooks/useModalDismiss';

export type FindCrackResource = 'ofme' | 'gcw' | 'csrinru' | 'luatools';

interface FindCrackModalProps {
  onClose: () => void;
  onSelect: (site: FindCrackResource) => void;
}

export const FindCrackModal: React.FC<FindCrackModalProps> = ({ onClose, onSelect }) => {
  // ESC closes the popup (consistent with the other modals); outside clicks
  // are already handled by the overlay below.
  useModalDismiss(onClose);
  return (
    <div className="modal-overlay" onClick={onClose}>
      <div className="modal-container" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <span className="modal-title">
            Find Crack — <strong style={{ color: '#ffffff' }}>Select source</strong>
          </span>
          <button onClick={onClose} className="modal-close-btn">
            &times;
          </button>
        </div>

        <div className="modal-separator"></div>

        <div className="modal-body">
          <p className="settings-desc" style={{ textAlign: 'center', marginBottom: '4px' }}>
            Choose a crack source to open in your browser, or browse LuaTools Fixes.
          </p>

          <div
            className="home-action-grid"
            style={{ gridTemplateColumns: 'repeat(2, 172px)', justifyContent: 'center' }}
          >
            <button className="game-action-btn" onClick={() => onSelect('ofme')} title="online-fix.me">
              OFME
            </button>
            <button className="game-action-btn" onClick={() => onSelect('gcw')} title="gamecopyworld">
              GCW
            </button>
            <button className="game-action-btn" onClick={() => onSelect('csrinru')} title="cs.rin.ru">
              CSRINRU
            </button>
            <button className="game-action-btn" onClick={() => onSelect('luatools')} title="LuaTools Fixes">
              LuaTools
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
