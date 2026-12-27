import { useEffect, useState } from 'react';
import { ModalShell } from '../ui/ModalShell';

const SAVE_WARNING_DELAY_S = 10;

/**
 * 10-second non-skippable warning shown before committing achievement changes,
 * alerting the user that edits on owned/shared games sync to Steam servers
 * permanently and that bulk unlocks are discouraged.
 */
export const SaveAchievementsConfirmModal = ({
  onConfirm,
  onCancel,
}: {
  onConfirm: (dontShowAgain: boolean) => void;
  onCancel: () => void;
}) => {
  const [remaining, setRemaining] = useState(SAVE_WARNING_DELAY_S);
  const [dontShowAgain, setDontShowAgain] = useState(false);

  useEffect(() => {
    if (remaining <= 0) return;
    const timer = window.setTimeout(() => setRemaining((value) => Math.max(0, value - 1)), 1000);
    return () => window.clearTimeout(timer);
  }, [remaining]);

  return (
    <ModalShell
      title="Confirm achievement changes"
      onClose={onCancel}
      closeOnOverlayClick={false}
      closeOnEscape={false}
      containerClassName="uninstall-modal"
      bodyClassName="uninstall-modal-body"
    >
      <p className="uninstall-modal-lead">Saving achievements on an owned game syncs directly to Steam.</p>
      <p className="uninstall-modal-copy">
        If you own this game (or play it via Steam Family), these achievements will be saved to Steam servers, will
        appear on your profile, and might not be changeable anymore.
      </p>
      <p className="uninstall-modal-copy">
        Unlocking all achievements at once is discouraged to avoid drawing unwanted attention even though Steam doesn't
        really care.
      </p>

      <div className="uninstall-option-card">
        <label className="uninstall-userdata-row">
          <span className="uninstall-userdata-text">Don&apos;t show up again</span>
          <input
            type="checkbox"
            className="crack-checkbox-input"
            checked={dontShowAgain}
            onChange={(e) => setDontShowAgain(e.target.checked)}
          />
          <span className="crack-checkbox-box" aria-hidden="true" />
        </label>
      </div>

      <div className="uninstall-modal-actions">
        <button
          type="button"
          className="uninstall-btn uninstall-btn-danger"
          disabled={remaining > 0}
          onClick={() => onConfirm(dontShowAgain)}
        >
          {remaining > 0 ? `Edit anyway (${remaining})` : 'Edit anyway'}
        </button>
        <button type="button" className="uninstall-btn uninstall-btn-secondary" onClick={onCancel}>
          Cancel
        </button>
      </div>
    </ModalShell>
  );
};
