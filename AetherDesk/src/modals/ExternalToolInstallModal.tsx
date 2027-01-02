import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { ModalShell } from '../ui/ModalShell';
import { toErrorMessage } from '../util/errors';
import { describeExternalToolProgress, formatToolBytes } from '../util/externalToolProgress';
import {
  EXTERNAL_TOOL_PROGRESS_EVENT,
  type ExternalToolInstallProgress,
  type ExternalToolStatus,
} from '../types/externalTools';

export interface ExternalToolInstallModalProps {
  status: ExternalToolStatus;
  onInstalled: (updated: ExternalToolStatus) => void;
  onCancel: () => void;
}

const describeModal = (
  status: ExternalToolStatus
): { title: string; copy: string; actionLabel: string; doneTitle: string; doneCopy: string } => {
  const size = formatToolBytes(status.downloadSizeBytes);
  if (status.state === 'outdated') {
    const installed = status.installedVersion ?? 'unknown';
    return {
      title: `Update ${status.displayName}`,
      copy: `${status.displayName} ${status.requiredVersion} is required by this version of AetherDesk (installed: ${installed}). Download and install the update now (~${size})?`,
      actionLabel: 'Update',
      doneTitle: `${status.displayName} Updated`,
      doneCopy: `${status.displayName} (${status.requiredVersion}) has been updated successfully.`,
    };
  }
  if (status.state === 'corrupted') {
    return {
      title: `Reinstall ${status.displayName}`,
      copy: `${status.displayName} is incomplete or missing required files. Download and reinstall ${status.requiredVersion} now (~${size})?`,
      actionLabel: 'Reinstall',
      doneTitle: `${status.displayName} Reinstalled`,
      doneCopy: `${status.displayName} (${status.requiredVersion}) has been reinstalled successfully.`,
    };
  }
  return {
    title: `Install ${status.displayName}`,
    copy: `${status.displayName} is not installed yet. Do you want to install it?`,
    actionLabel: 'Install',
    doneTitle: `${status.displayName} Installed`,
    doneCopy: `${status.displayName} (${status.requiredVersion}) has been installed successfully.`,
  };
};

export const ExternalToolInstallModal = ({ status, onInstalled, onCancel }: ExternalToolInstallModalProps) => {
  const [installing, setInstalling] = useState(false);
  const [progress, setProgress] = useState<ExternalToolInstallProgress | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [installedStatus, setInstalledStatus] = useState<ExternalToolStatus | null>(null);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;

    void listen<ExternalToolInstallProgress>(EXTERNAL_TOOL_PROGRESS_EVENT, (event) => {
      if (event.payload.toolId === status.toolId) {
        setProgress(event.payload);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, [status.toolId]);

  const handleInstall = async () => {
    if (installing || installedStatus) return;
    setInstalling(true);
    setError(null);
    setProgress(null);

    try {
      const updated = await invoke<ExternalToolStatus>('install_external_tool', {
        toolId: status.toolId,
      });
      setInstalledStatus(updated);
    } catch (err: unknown) {
      setError(toErrorMessage(err));
    } finally {
      setInstalling(false);
    }
  };

  const { title, copy, actionLabel, doneTitle, doneCopy } = describeModal(status);
  const progressInfo = describeExternalToolProgress(progress);

  const handleDismiss = () => {
    if (installing) return;
    if (installedStatus) {
      onInstalled(installedStatus);
      return;
    }
    onCancel();
  };

  return (
    <ModalShell
      title={installedStatus ? doneTitle : title}
      onClose={handleDismiss}
      closeDisabled={installing}
      containerClassName="uninstall-modal"
      bodyClassName="uninstall-modal-body"
    >
      <p className="uninstall-modal-copy">{installedStatus ? doneCopy : copy}</p>

      {installing && (
        <div className="tool-install-progress" aria-live="polite">
          <div className="tool-install-progress-label">{progressInfo.label}</div>
          <div className="tool-install-progress-track">
            <div className="tool-install-progress-bar" style={{ width: `${progressInfo.percent}%` }} />
          </div>
        </div>
      )}

      {error && <div className="tool-install-error">{error}</div>}

      <div className="uninstall-modal-actions">
        {installedStatus ? (
          <button
            type="button"
            className="uninstall-btn uninstall-btn-primary"
            onClick={() => onInstalled(installedStatus)}
          >
            Close
          </button>
        ) : (
          <>
            <button
              type="button"
              className="uninstall-btn uninstall-btn-primary"
              onClick={handleInstall}
              disabled={installing}
            >
              {installing ? 'Installing...' : error ? 'Retry' : actionLabel}
            </button>
            <button
              type="button"
              className="uninstall-btn uninstall-btn-secondary"
              onClick={onCancel}
              disabled={installing}
            >
              Cancel
            </button>
          </>
        )}
      </div>
    </ModalShell>
  );
};
