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
