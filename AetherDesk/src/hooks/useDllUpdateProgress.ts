import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { DLL_UPDATE_PROGRESS_EVENT, DllUpdatePhase, DllUpdateProgress } from '../constants/updates';

export interface DllUpdateState {
  phase: DllUpdatePhase;
  /** 0..100 across the whole install/update, not just the download. */
  progress: number;
  /** Seconds since the first progress event, so a stalled download is visible. */
  elapsedSeconds: number;
}

const PHASE_PROGRESS: Record<DllUpdatePhase, number> = {
  'looking-up': 5,
  downloading: 5,
  verifying: 82,
  installing: 92,
};

const DOWNLOAD_END = 78;

const overallProgress = ({ phase, downloadedBytes, totalBytes }: DllUpdateProgress): number => {
  if (phase !== 'downloading') return PHASE_PROGRESS[phase];
  if (totalBytes === null || totalBytes <= 0) return PHASE_PROGRESS.downloading;

  const ratio = Math.min(1, Math.max(0, downloadedBytes / totalBytes));
  const band = DOWNLOAD_END - PHASE_PROGRESS.downloading;
  return Math.round(PHASE_PROGRESS.downloading + band * ratio);
};

/**
 * Subscribes to `dll-update://progress` events emitted by
 * `commands/aether_dll.rs` while AetherDLL is installed or updated.
 *
 * Pass `active:false` when no DLL install/update is running so the listener is
 * torn down and state resets cleanly between runs.
 */
export const useDllUpdateProgress = (active: boolean): DllUpdateState | null => {
  const [progress, setProgress] = useState<DllUpdateProgress | null>(null);
  const [startedAt, setStartedAt] = useState<number | null>(null);
  const [now, setNow] = useState(0);

  useEffect(() => {
    if (!active) {
      setProgress(null);
      setStartedAt(null);
      return;
    }

    let unlisten: (() => void) | undefined;
    let cancelled = false;

    listen<DllUpdateProgress>(DLL_UPDATE_PROGRESS_EVENT, (event) => {
      if (cancelled) return;
      const payload = event.payload;
      if (!payload) return;
      setStartedAt((previous) => previous ?? Date.now());
      setNow(Date.now());
      setProgress(payload);
    })
      .then((off) => {
        if (cancelled) {
          off();
          return;
        }
        unlisten = off;
      })
      .catch((error) => console.warn('DLL update listener failed:', error));

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [active]);

  useEffect(() => {
    if (!active || startedAt === null) return;
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [active, startedAt]);

  if (!progress) return null;
  const elapsedSeconds = startedAt === null ? 0 : Math.max(0, Math.floor((now - startedAt) / 1000));
  return {
    phase: progress.phase,
    progress: overallProgress(progress),
    elapsedSeconds,
  };
};
