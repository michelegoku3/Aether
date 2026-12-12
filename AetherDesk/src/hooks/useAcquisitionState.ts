import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { ACQUISITION_STATE_EVENT, type AcquisitionSnapshot, isAcquisitionTerminal } from '../constants/library';

const isNewerSnapshot = (prev: AcquisitionSnapshot | null, next: AcquisitionSnapshot): boolean => {
  if (!prev) return true;
  if (next.jobId !== prev.jobId) return next.jobId > prev.jobId;
  return next.seq > prev.seq;
};

/**
 * Subscribes to the backend's explicit acquisition state machine for a single
 * AppID. Hydrates any already-running job on mount, ignores stale/out-of-order
 * events via monotonic `(jobId, seq)`, and exposes cooperative cancellation.
 */
export function useAcquisitionState(appId: number | null) {
  const [snapshot, setSnapshot] = useState<AcquisitionSnapshot | null>(null);
  const [isCancelling, setIsCancelling] = useState(false);

  useEffect(() => {
    setSnapshot(null);
    setIsCancelling(false);
    if (!appId || appId <= 0) return;

    let unlisten: (() => void) | undefined;
    let disposed = false;

    const applyIncoming = (incoming: AcquisitionSnapshot | null | undefined) => {
      if (disposed || !incoming || incoming.appId !== appId) return;
      setSnapshot((prev) => (isNewerSnapshot(prev, incoming) ? incoming : prev));
      if (isAcquisitionTerminal(incoming.phase) || !incoming.cancellable) {
        setIsCancelling(false);
      }
    };

    Promise.resolve(
      listen<AcquisitionSnapshot>(ACQUISITION_STATE_EVENT, (event) => {
        applyIncoming(event.payload);
      })
    )
      .then((off) => {
        if (typeof off !== 'function') return;
        if (disposed) {
          off();
          return;
        }
        unlisten = off;
      })
      .catch(() => {});

    Promise.resolve(invoke<AcquisitionSnapshot | null>('get_acquisition_state', { appId }))
      .then((current) => {
        applyIncoming(current);
      })
      .catch(() => {});

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [appId]);

  const isActive = snapshot !== null && !isAcquisitionTerminal(snapshot.phase);
  const canCancel = isActive && snapshot.cancellable && !isCancelling;

  const cancel = useCallback(async (): Promise<boolean> => {
    if (!appId || appId <= 0) return false;
    setIsCancelling(true);
    try {
      const accepted = await invoke<boolean>('cancel_acquisition', { appId });
      if (!accepted) setIsCancelling(false);
      return accepted;
    } catch {
      setIsCancelling(false);
      return false;
    }
  }, [appId]);

  return {
    snapshot,
    isActive,
    canCancel,
    isCancelling,
    cancel,
  };
}
