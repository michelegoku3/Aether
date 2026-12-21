import { ModalShell } from '../ui/ModalShell';

export interface InstallLocationWarningModalProps {
  /** Human-readable path where `AetherDesk.exe` is currently located. */
  installRoot: string;
  /** Label of the protected folder (e.g. `Desktop`, `Downloads`, `drive root`). */
  protectedFolder: string;
  /** Opens the current install folder in Explorer so the user can move it. */
  onOpenFolder: () => void;
  /** Closes AetherDesk so the executable lock is released before moving it. */
  onCloseApp: () => void;
}

/**
 * Blocking warning shown when AetherDesk is launched directly from a shared
 * user folder (Desktop, Downloads, Documents, Home, AppData) or a drive root.
 *
 * Cannot be dismissed because running portable AetherDesk outside its own
 * folder breaks self-updates and scatters `AetherData` into the parent folder.
 */
export const InstallLocationWarningModal = ({
  installRoot,
  protectedFolder,
  onOpenFolder,
  onCloseApp,
}: InstallLocationWarningModalProps) => (
  <ModalShell
    title="AetherDesk is not in its own folder"
    onClose={onCloseApp}
    closeDisabled={true}
    closeOnOverlayClick={false}
    closeOnEscape={false}
    hideCloseButton={true}
    containerClassName="uninstall-modal"
    bodyClassName="uninstall-modal-body"
  >
    <p className="uninstall-modal-copy">
      AetherDesk is running directly from <strong>{protectedFolder}</strong> (<code>{installRoot}</code>).
    </p>
    <p className="uninstall-modal-copy">
      AetherDesk is a portable app and cannot work or update properly outside its own folder. Close AetherDesk, move{' '}
      <code>AetherDesk.exe</code> (and <code>AetherData</code>, if present) into a folder named <code>AetherDesk</code>,
      and reopen it from there.
    </p>
    <p className="uninstall-modal-copy">
      If you want a shortcut to place on your Desktop or anywhere else, click the <strong>Shortcut</strong> button in{' '}
      <strong>Settings → Aether</strong>.
    </p>

    <div className="uninstall-modal-actions">
      <button type="button" className="uninstall-btn uninstall-btn-secondary" onClick={onOpenFolder}>
        Open Folder
      </button>
      <button type="button" className="uninstall-btn uninstall-btn-primary" onClick={onCloseApp} autoFocus>
        Close AetherDesk
      </button>
    </div>
  </ModalShell>
);
