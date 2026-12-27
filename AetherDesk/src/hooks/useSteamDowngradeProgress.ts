import { STEAM_DOWNGRADE_PROGRESS_EVENT, SteamDowngradePhase, SteamDowngradeProgress } from '../constants/updates';
import { usePhaseProgressEvent } from './usePhaseProgressEvent';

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
  const { payload: progress, elapsedSeconds } = usePhaseProgressEvent<SteamDowngradeProgress>(
    STEAM_DOWNGRADE_PROGRESS_EVENT,
    active,
    'Steam downgrade'
  );

  if (!progress) return null;

  return {
    phase: progress.phase,
    completedPackages: progress.completedPackages,
    totalPackages: progress.totalPackages,
    targetBuild: progress.targetBuild,
    progress: overallProgress(progress),
    elapsedSeconds,
  };
};
