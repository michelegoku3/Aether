import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { STEAM_DOWNGRADE_PROGRESS_EVENT, SteamDowngradePhase, SteamDowngradeProgress } from '../constants/updates';

export interface SteamDowngradeState {
  phase: SteamDowngradePhase;
  completedPackages: number;
  totalPackages: number;
  targetBuild: number;
  /** 0..100 across the full downgrade lifecycle. */
  progress: number;
  elapsedSeconds: number;
}

const PHASE_PROGRESS: Record<SteamDowngradePhase, number> = {
  'fetching-manifest': 5,
  downloading: 10,
  'closing-steam': 72,
  applying: 80,
  verifying: 92,
  restarting: 98,
};

const DOWNLOAD_END = 70;

const overallProgress = ({ phase, completedPackages, totalPackages }: SteamDowngradeProgress): number => {
  if (phase !== 'downloading') return PHASE_PROGRESS[phase];
  if (totalPackages <= 0) return PHASE_PROGRESS.downloading;
  const ratio = Math.min(1, Math.max(0, completedPackages / totalPackages));
  const band = DOWNLOAD_END - PHASE_PROGRESS.downloading;
  return Math.round(PHASE_PROGRESS.downloading + band * ratio);
};

/**
 * Subscribes to `steam-downgrade://progress` events emitted by
 * `commands/steam.rs` while a native Steam client downgrade is running.
 */
export const useSteamDowngradeProgress = (active: boolean): SteamDowngradeState | null => {
  const [progress, setProgress] = useState<SteamDowngradeProgress | null>(null);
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

    listen<SteamDowngradeProgress>(STEAM_DOWNGRADE_PROGRESS_EVENT, (event) => {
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
      .catch((error) => console.warn('Steam downgrade listener failed:', error));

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
    completedPackages: progress.completedPackages,
    totalPackages: progress.totalPackages,
    targetBuild: progress.targetBuild,
    progress: overallProgress(progress),
    elapsedSeconds,
  };
};
