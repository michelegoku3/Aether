import type { ExternalToolInstallProgress } from '../types/externalTools';

export const formatToolBytes = (bytes: number): string => {
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
};

export const describeExternalToolProgress = (
  progress: ExternalToolInstallProgress | null
): { label: string; percent: number } => {
  if (!progress) {
    return { label: 'Starting download...', percent: 0 };
  }
  switch (progress.phase) {
    case 'downloading': {
      const total = progress.totalBytes && progress.totalBytes > 0 ? progress.totalBytes : null;
      const percent = total ? Math.min(95, Math.round((progress.downloadedBytes / total) * 95)) : 30;
      const detail = total
        ? `${formatToolBytes(progress.downloadedBytes)} / ${formatToolBytes(total)}`
        : formatToolBytes(progress.downloadedBytes);
      return { label: `Downloading... (${detail})`, percent };
    }
    case 'verifying':
      return { label: 'Verifying SHA-256 checksum...', percent: 96 };
    case 'extracting':
      return { label: 'Extracting into ExternalTools...', percent: 98 };
    case 'finalizing':
      return { label: 'Finalizing...', percent: 100 };
  }
};
