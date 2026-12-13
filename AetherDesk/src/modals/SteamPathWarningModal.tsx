import { ModalShell } from '../ui/ModalShell';

export interface SteamPathWarningModalProps {
  /** User pressed "Go to Settings" — caller switches tab and closes. */
  onGoToSettings: () => void;
}

/**
 * No-Steam-path warning.
 *
 * Shown on startup and whenever the user leaves the Settings tab (or tries to
 * save) without a valid stored Steam path. It reappears until a valid path is
 * configured, because every Steam-dependent feature needs it.
 */
export const SteamPathWarningModal = ({ onGoToSettings }: SteamPathWarningModalProps) => (
  <ModalShell
    title="Steam path not found"
    onClose={onGoToSettings}
    closeDisabled={true}
    closeOnOverlayClick={false}
    closeOnEscape={false}
    hideCloseButton={true}
    containerClassName="uninstall-modal"
    bodyClassName="uninstall-modal-body"
  >
    <p className="uninstall-modal-copy">
      No valid Steam installation path was found. AetherDesk needs to know where Steam is installed.
    </p>
    <p className="uninstall-modal-copy">
      Go to Settings and set your Steam installation path (or use Auto Detect), then restart AetherDesk and Steam to be
      safe.
    </p>

    <div className="uninstall-modal-actions">
      <button type="button" className="uninstall-btn uninstall-btn-primary" onClick={onGoToSettings} autoFocus>
        Go to Settings
      </button>
    </div>
  </ModalShell>
);
