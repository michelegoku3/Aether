import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

export interface PhaseProgressEventState<T> {
  payload: T | null;
  elapsedSeconds: number;
}

/**
 * Subscribes to a backend progress event while `active` is true and tracks
 * elapsed seconds since the first event arrived. Tears down and resets when
 * `active` becomes false so stale progress never leaks into the next run.
 */
export const usePhaseProgressEvent = <T>(
  eventName: string,
  active: boolean,
  logLabel: string
): PhaseProgressEventState<T> => {
  const [payload, setPayload] = useState<T | null>(null);
  const [startedAt, setStartedAt] = useState<number | null>(null);
  const [now, setNow] = useState(0);

  useEffect(() => {
    if (!active) {
      setPayload(null);
      setStartedAt(null);
      return;
    }

    let unlisten: (() => void) | undefined;
    let cancelled = false;

    listen<T>(eventName, (event) => {
      if (cancelled || !event.payload) return;
      const tick = Date.now();
      setStartedAt((previous) => previous ?? tick);
      setNow(tick);
      setPayload(event.payload);
    })
      .then((off) => {
        if (cancelled) {
          off();
          return;
        }
        unlisten = off;
      })
      .catch((error) => console.warn(`${logLabel} listener failed:`, error));

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [active, eventName, logLabel]);

  useEffect(() => {
    if (!active || startedAt === null) return;
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [active, startedAt]);

  const elapsedSeconds = startedAt === null ? 0 : Math.max(0, Math.floor((now - startedAt) / 1000));
  return { payload, elapsedSeconds };
};
