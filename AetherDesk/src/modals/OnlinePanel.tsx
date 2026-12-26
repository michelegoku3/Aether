import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { LibraryActionGame } from './LibraryGameActionsModal';
import { openInFileManager } from '../util/paths';
import { toErrorMessage } from '../util/errors';
import { useModalDismiss, useOverlayDismiss } from '../hooks/useModalDismiss';
import type { OnlineActionResult, OnlineEnableRequest, OnlinePlan, OnlineStatus } from '../types/online';
import { applyAetherManagedLocks, emptyRequest } from '../types/online';
import { OnlineDetectionSection } from './online/OnlineDetectionSection';
import { OnlineConfigSection } from './online/OnlineConfigSection';
import { CleanupModal } from './CleanupModal';
import { ExternalToolInstallModal } from './ExternalToolInstallModal';
import type { ExternalToolStatus } from '../types/externalTools';
import { toast } from '../ui/toastStore';

// Re-export all online domain types for backwards compatibility with any callers
export * from '../types/online';

interface OnlinePanelProps {
  game: LibraryActionGame;
  onClose: () => void;
}

export const OnlinePanel = ({ game, onClose }: OnlinePanelProps) => {
  const [plan, setPlan] = useState<OnlinePlan | null>(null);
  const [status, setStatus] = useState<OnlineStatus | null>(null);
  const [request, setRequest] = useState<OnlineEnableRequest>(() => emptyRequest(Number(game.appId) || 0));
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  // Journal-less Disable: confirmation text, then the verify-integrity warning.
  const [cleanupConfirm, setCleanupConfirm] = useState<string | null>(null);
  const [cleanupWarning, setCleanupWarning] = useState<string | null>(null);
  const [cleanupBusy, setCleanupBusy] = useState(false);
  const [uco2InstallStatus, setUco2InstallStatus] = useState<ExternalToolStatus | null>(null);

  const refresh = useCallback(
    async (options?: { suppressPlanError?: boolean }) => {
      try {
        const appId = Number(game.appId);
        const [planOutcome, statusResult, savedRequest] = await Promise.all([
          invoke<OnlinePlan>('plan_online', { appId }).then(
            (value) => ({ ok: true as const, value }),
            (error) => ({ ok: false as const, error })
          ),
          invoke<OnlineStatus>('get_online_status', { appId }),
          invoke<OnlineEnableRequest | null>('get_online_preferences', { appId }),
        ]);
        setStatus(statusResult);
        if (!planOutcome.ok) {
          setPlan(null);
          if (!options?.suppressPlanError) {
            toast.error(`Plan unavailable: ${planOutcome.error}`);
          }
          return;
        }
        const planResult = planOutcome.value;
        setPlan(planResult);
        setRequest((previous) => {
          const base = emptyRequest(previous.ogAppId || appId || 0);
          const merged: OnlineEnableRequest = savedRequest
            ? {
                ...base,
                ...savedRequest,
                photon: { ...base.photon, ...savedRequest.photon },
                eos: { ...base.eos, ...savedRequest.eos },
                playfab: { ...base.playfab, ...savedRequest.playfab },
                coherence: { ...base.coherence, ...savedRequest.coherence },
              }
            : {
                ...previous,
                ogAppId: previous.ogAppId || appId || 0,
              };
          const locked = applyAetherManagedLocks(merged);
          const hasBolt = planResult.detection.backends.photon === 'bolt' || !!planResult.detection.backends.photonBolt;
          if (hasBolt) {
            return { ...locked, photon: { ...locked.photon, keepGameApp: true } };
          }
          return locked;
        });
      } catch (err) {
        toast.error(`Plan unavailable: ${err}`);
      } finally {
        setLoading(false);
      }
    },
    [game.appId]
  );

  useEffect(() => {
    refresh();
  }, [refresh]);

  useModalDismiss(onClose, busy || cleanupConfirm !== null || cleanupWarning !== null || uco2InstallStatus !== null);
  const handleOverlayClick = useOverlayDismiss(
    onClose,
    busy || cleanupConfirm !== null || cleanupWarning !== null || uco2InstallStatus !== null
  );

  const executeEnable = async () => {
    setBusy(true);
    try {
      const result = await invoke<OnlineActionResult>('enable_online', {
        appId: Number(game.appId),
        request,
      });
      // A presence-config failure happens after the files are deployed: it is
      // a warning on a successful enable, not an error that invites a retry.
      const text = result.warning ? `${result.message} ${result.warning}` : result.message;
      toast.show(text, result.success ? (result.warning ? 'warning' : 'success') : 'error');
      await refresh();
    } catch (err) {
      toast.error(`Enable failed: ${toErrorMessage(err)}`);
    } finally {
      setBusy(false);
    }
  };

  const handleEnable = async () => {
    try {
      const toolStatus = await invoke<ExternalToolStatus>('get_external_tool_status', {
        toolId: 'uco2',
      });
      if (toolStatus.state !== 'ready') {
        setUco2InstallStatus(toolStatus);
        return;
      }
    } catch (err) {
      toast.error(`Failed to check UCOnline2 status: ${toErrorMessage(err)}`);
      return;
    }
    await executeEnable();
  };

  const runDisable = async (confirmCleanup: boolean) => {
    setBusy(true);
    try {
      const result = await invoke<OnlineActionResult>('disable_online', {
        appId: Number(game.appId),
        confirmCleanup,
      });
      if (result.confirmationRequired) {
        // Not an error: the journal is gone, so ask before deleting anything.
        setCleanupConfirm(result.message);
        return;
      }
      if (result.warning) setCleanupWarning(result.warning);
      toast.show(result.message, result.success ? 'success' : 'error');
      await refresh({ suppressPlanError: Boolean(result.warning) });
    } catch (err) {
      toast.error(`Disable failed: ${toErrorMessage(err)}`);
    } finally {
      setBusy(false);
    }
  };

  const confirmCleanup = async () => {
    setCleanupBusy(true);
    try {
      await runDisable(true);
      setCleanupConfirm(null);
    } finally {
      setCleanupBusy(false);
    }
  };

  const handleReset = async () => {
    const appId = Number(game.appId) || 0;
    try {
      await invoke('clear_online_preferences', { appId });
      setRequest(emptyRequest(appId));
    } catch (err) {
      toast.error(`Reset failed: ${err}`);
    }
  };

  const openFolder = async (folder: string) => {
    try {
      await openInFileManager(folder);
    } catch (err) {
      toast.error(`Could not open the folder: ${err}`);
    }
  };

  const enabled = status?.state === 'enabled';
  const broken = status?.state === 'broken';
  const blocked = !plan?.prerequisites.bundleOk || (plan?.prerequisites.errors.length ?? 0) > 0;
  const primaryDisabled = enabled || broken ? busy : blocked || busy;
  const bundleUpdate =
    enabled &&
    !!plan?.prerequisites.bundleVersion &&
    !!status?.record?.bundleVersion &&
    plan.prerequisites.bundleVersion !== status.record.bundleVersion;

  return (
    <>
      <div className="modal-overlay" onClick={handleOverlayClick}>
        <div className="modal-container op-container" onClick={(e) => e.stopPropagation()}>
          <div className="op-header">
            <h3 className="op-header-title">
              Enable Online: {game.name} ({game.appId})
            </h3>
            <button type="button" className="op-close" onClick={onClose} disabled={busy} aria-label="Close">
              ×
            </button>
          </div>

          <div className="op-body">
            {loading ? (
              <div className="op-muted">Analyzing the game...</div>
            ) : (
              <>
                {plan && <OnlineDetectionSection plan={plan} onOpenFolder={openFolder} />}

                {plan && (
                  <OnlineConfigSection plan={plan} request={request} enabled={enabled} setRequest={setRequest} />
                )}
              </>
            )}
          </div>

          <div className="op-footer">
            {bundleUpdate && (
              <button
                type="button"
                className={`modal-btn op-footer-btn op-btn${blocked || busy ? ' op-btn--disabled' : ''}`}
                onClick={handleEnable}
                disabled={blocked || busy}
                title={`Update deployed files to ${plan?.prerequisites.bundleVersion ?? 'the current bundle'}`}
              >
                {busy ? 'Updating...' : `Update ${plan?.prerequisites.bundleVersion ?? ''}`.trim()}
              </button>
            )}
            <button
              type="button"
              className={`modal-btn op-footer-btn ${enabled || broken ? 'op-btn--ghost' : 'op-btn'}${
                primaryDisabled ? ' op-btn--disabled' : ''
              }`}
              onClick={enabled || broken ? () => runDisable(false) : handleEnable}
              disabled={primaryDisabled}
              title={!enabled && !broken && blocked ? 'Resolve the missing prerequisites first' : undefined}
            >
              {busy ? (enabled || broken ? 'Disabling...' : 'Enabling...') : enabled || broken ? 'Disable' : 'Enable'}
            </button>
            <button
              type="button"
              className={`modal-btn op-footer-btn op-btn--ghost${enabled || broken || busy ? ' op-btn--disabled' : ''}`}
              onClick={handleReset}
              disabled={enabled || broken || busy}
            >
              Reset
            </button>
          </div>
        </div>
      </div>

      {cleanupConfirm && (
        <CleanupModal
          mode="confirm"
          title="Remove UCOnline2 files?"
          text={cleanupConfirm}
          busy={cleanupBusy}
          onConfirm={() => void confirmCleanup()}
          onClose={() => setCleanupConfirm(null)}
        />
      )}
      {cleanupWarning && (
        <CleanupModal
          mode="warning"
          title="UCOnline2 files removed"
          text={cleanupWarning}
          onClose={() => setCleanupWarning(null)}
        />
      )}
      {uco2InstallStatus && (
        <ExternalToolInstallModal
          status={uco2InstallStatus}
          onInstalled={() => {
            setUco2InstallStatus(null);
            void refresh();
          }}
          onCancel={() => setUco2InstallStatus(null)}
        />
      )}
    </>
  );
};
