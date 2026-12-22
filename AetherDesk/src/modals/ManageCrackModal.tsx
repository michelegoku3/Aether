import { useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { ModalShell } from '../ui/ModalShell';
import type { CrackTargetGame } from './CrackModal';
import { toErrorMessage } from '../util/errors';
import { toast } from '../ui/toastStore';

export interface RemoveCrackResult {
  message: string;
  warning?: string | null;
}

export interface ManageCrackModalProps {
  game: CrackTargetGame;
  /**
   * Current crack was removed and backup cleared; open CrackModal directly
   * without going through SavedCrackModal.
   */
  onNewCrack: (cleanupMessage: string, warning?: string) => void;
  /** Current crack was removed and backup cleared; stay on Home. */
  onRemoved: (message: string, warning?: string) => void;
  /** Close without modifying the game or its backup. */
  onCancel: () => void;
}

type BusyAction = 'new' | 'remove' | null;

/**
 * Shown when Home's "Manage Crack" button is clicked for a game that has an
 * applied crack. Both actions remove the applied crack and delete the saved
 * crack backup before completing.
 */
export const ManageCrackModal = ({ game, onNewCrack, onRemoved, onCancel }: ManageCrackModalProps) => {
  const [busyAction, setBusyAction] = useState<BusyAction>(null);
  const isBusy = busyAction !== null;

  const runRemoval = async (action: 'new' | 'remove') => {
    if (isBusy) return;
    setBusyAction(action);
    try {
      const result = await invoke<RemoveCrackResult>('remove_applied_crack', {
        appId: Number(game.appId),
      });
      const warning = result.warning ?? undefined;
      if (action === 'new') {
        onNewCrack(result.message, warning);
      } else {
        onRemoved(result.message, warning);
      }
    } catch (err: unknown) {
      toast.error(toErrorMessage(err));
      setBusyAction(null);
    }
  };

  return (
    <ModalShell
      title="Manage Crack"
      onClose={onCancel}
      closeDisabled={isBusy}
      containerClassName="uninstall-modal"
      bodyClassName="uninstall-modal-body"
    >
      <p className="uninstall-modal-lead">
        A crack is currently applied to <strong style={{ color: '#ffffff' }}>{game.name}</strong>.
      </p>
      <p className="uninstall-modal-copy">
        Choose New Crack to remove the current crack and apply a different one, or Remove Crack to restore the original
        game files and delete the saved crack backup.
      </p>

      <div className="uninstall-modal-actions">
        <button
          type="button"
          className="uninstall-btn uninstall-btn-primary"
          onClick={() => void runRemoval('new')}
          disabled={isBusy}
        >
          {busyAction === 'new' ? 'Working…' : 'New Crack'}
        </button>
        <button
          type="button"
          className="uninstall-btn uninstall-btn-danger"
          onClick={() => void runRemoval('remove')}
          disabled={isBusy}
        >
          {busyAction === 'remove' ? 'Working…' : 'Remove Crack'}
        </button>
      </div>
    </ModalShell>
  );
};
