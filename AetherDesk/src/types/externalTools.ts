export type ExternalToolId = 'steamless' | 'uco2' | 'ludusavi' | 'rclone';

export type ExternalToolState = 'ready' | 'missing' | 'corrupted' | 'outdated';

export interface ExternalToolStatus {
  toolId: ExternalToolId;
  displayName: string;
  state: ExternalToolState;
  installedVersion: string | null;
  requiredVersion: string;
  downloadSizeBytes: number;
}

export interface ExternalToolInstallProgress {
  toolId: ExternalToolId;
  phase: 'downloading' | 'verifying' | 'extracting' | 'finalizing';
  downloadedBytes: number;
  totalBytes: number | null;
}

export const EXTERNAL_TOOL_PROGRESS_EVENT = 'external-tool-install-progress';
