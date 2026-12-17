import { ModalShell } from '../ui/ModalShell';

export interface SteamRestartPromptModalProps {
  /** Save + restart in flight: dismiss gestures and both buttons are disabled. */
  busy: boolean;
  /** User confirmed: saves settings and restarts Steam so the changes take effect. */
  onConfirm: () => void;
  /** X / Escape / overlay / Cancel — abort the save without restarting Steam. */
  onCancel: () => void;
}

/**
 * Pre-save confirmation shown when Steam is running and the pending changes
 * include settings that require a Steam restart to take effect.
 */
export const SteamRestartPromptModal = ({ busy, onConfirm, onCancel }: SteamRestartPromptModalProps) => (
  <ModalShell
    title="Restart Steam?"
    onClose={onCancel}
    closeDisabled={busy}
    containerClassName="uninstall-modal"
    bodyClassName="uninstall-modal-body"
  >
    <p className="uninstall-modal-lead">Some enabled settings require restarting Steam to take effect.</p>
    <p className="uninstall-modal-copy">
      Save settings and restart Steam now? If you have a game open, save it first because it will be closed too.
    </p>

    <div className="uninstall-modal-actions">
      <button type="button" className="uninstall-btn uninstall-btn-danger" onClick={onConfirm} disabled={busy}>
        {busy ? 'Restarting…' : 'Restart Steam'}
      </button>
      <button type="button" className="uninstall-btn uninstall-btn-secondary" onClick={onCancel} disabled={busy}>
        Cancel
      </button>
    </div>
  </ModalShell>
);
