import { ModalShell } from '../ui/ModalShell';

export interface SteamRestartPromptModalProps {
  /** Restart in flight: dismiss gestures and both buttons are disabled. */
  busy: boolean;
  /** User confirmed: restarts Steam so the newly enabled settings take effect. */
  onConfirm: () => void;
  /** X / Escape / overlay / Later — keep the saved settings without restarting Steam now. */
  onCancel: () => void;
}

/**
 * Post-save prompt shown when Steam is running and one or more newly enabled
 * settings require a Steam restart to take effect.
 */
export const SteamRestartPromptModal = ({ busy, onConfirm, onCancel }: SteamRestartPromptModalProps) => (
  <ModalShell
    title="Restart Steam?"
    onClose={onCancel}
    closeDisabled={busy}
    containerClassName="uninstall-modal"
    bodyClassName="uninstall-modal-body"
  >
    <p className="uninstall-modal-lead">One or more enabled settings require restarting Steam to take effect.</p>
    <p className="uninstall-modal-copy">
      Restart Steam now? If you have a game open, save it first because it will be closed too.
    </p>

    <div className="uninstall-modal-actions">
      <button type="button" className="uninstall-btn uninstall-btn-danger" onClick={onConfirm} disabled={busy}>
        {busy ? 'Restarting…' : 'Restart Steam'}
      </button>
      <button type="button" className="uninstall-btn uninstall-btn-secondary" onClick={onCancel} disabled={busy}>
        Later
      </button>
    </div>
  </ModalShell>
);
