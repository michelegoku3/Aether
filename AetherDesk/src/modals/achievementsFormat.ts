import type { AchievementItemView } from '../types/achievements';

export const formatUnlockTime = (unixSeconds: number): string => {
  if (!unixSeconds || unixSeconds <= 0) return 'Unlocked (date unknown)';
  try {
    return `Unlocked ${new Date(unixSeconds * 1000).toLocaleString()}`;
  } catch {
    return `Unlocked (${unixSeconds})`;
  }
};

export const stripErrorCode = (raw: string): { code: string | null; text: string } => {
  for (const prefix of ['NO_SCHEMA:', 'NO_ACCOUNT:', 'STEAM_RUNNING:']) {
    if (raw.startsWith(prefix)) {
      return {
        code: prefix.slice(0, -1),
        text: raw.slice(prefix.length).trim(),
      };
    }
  }
  return { code: null, text: raw };
};

export const computeAchievementProgress = (
  progress: AchievementItemView['progress'],
  isModified: boolean,
  effectiveUnlocked: boolean
): { displayCurrent: number; progressPct: number } => {
  if (!progress) {
    return { displayCurrent: 0, progressPct: 0 };
  }
  const displayCurrent = isModified && effectiveUnlocked ? Math.max(progress.current, progress.max) : progress.current;
  const progressPct =
    progress.max > progress.min
      ? Math.max(0, Math.min(100, Math.round(((displayCurrent - progress.min) / (progress.max - progress.min)) * 100)))
      : 0;
  return { displayCurrent, progressPct };
};
