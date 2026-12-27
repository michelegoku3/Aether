import { getCachedCover } from '../../ui/coverCache';
import { formatKilobytes } from '../../util/format';
import type { ExternalToolStatus } from '../../types/externalTools';
import type { CloudProviderId, CloudSyncStatus, RemoteAppStatus, SavePathSource } from '../../types/cloud';

export type BackupTab = 'games' | 'setup';
export type GamesFilter = 'all' | 'withSaves' | 'noSaves' | 'conflicts';

export const PROVIDER_OPTIONS: Array<{ id: Exclude<CloudProviderId, 'local'>; label: string }> = [
  { id: 'drive', label: 'Google Drive' },
  { id: 'oneDrive', label: 'OneDrive' },
  { id: 'dropbox', label: 'Dropbox' },
  { id: 's3', label: 'S3 / Cloudflare R2' },
  { id: 'webdav', label: 'WebDAV' },
];

export const BACKUP_HINT_DISMISSED_KEY = 'aether_backup_hint_dismissed';

const GAMES_FILTER_ORDER: readonly GamesFilter[] = ['all', 'withSaves', 'noSaves', 'conflicts'];

export function nextGamesFilter(current: GamesFilter): GamesFilter {
  const idx = GAMES_FILTER_ORDER.indexOf(current);
  return GAMES_FILTER_ORDER[(idx + 1) % GAMES_FILTER_ORDER.length];
}

export function gamesFilterLabel(filter: GamesFilter, conflictCount: number): string {
  switch (filter) {
    case 'withSaves':
      return 'With Saves';
    case 'noSaves':
      return 'No Saves';
    case 'conflicts':
      return conflictCount > 0 ? `Conflicts (${conflictCount})` : 'Conflicts';
    default:
      return 'All';
  }
}

export function normalizeProviderId(raw: string): Exclude<CloudProviderId, 'local'> {
  switch (raw.toLowerCase()) {
    case 'onedrive':
      return 'oneDrive';
    case 'dropbox':
      return 'dropbox';
    case 's3':
      return 's3';
    case 'webdav':
      return 'webdav';
    default:
      return 'drive';
  }
}

export function buildBackupThumbCandidates(appId: number, imageUrl?: string | null): string[] {
  const seen = new Set<string>();
  const urls: string[] = [];
  const push = (url?: string | null) => {
    const trimmed = url?.trim();
    if (!trimmed || seen.has(trimmed)) return;
    seen.add(trimmed);
    urls.push(trimmed);
  };
  push(imageUrl);
  push(getCachedCover(String(appId))?.url);
  push(`https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/${appId}/header.jpg`);
  push(`https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/${appId}/header.jpg`);
  push(`https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/${appId}/capsule_231x87.jpg`);
  return urls;
}

export function saveSourceMeta(source: SavePathSource): { label: string; className: string } {
  switch (source) {
    case 'custom':
      return { label: 'Custom', className: 'backup-source-badge backup-source-badge--custom' };
    case 'ludusavi':
      return { label: 'PCGamingWiki', className: 'backup-source-badge backup-source-badge--ludusavi' };
    case 'steamUfs':
      return { label: 'Steam Cloud', className: 'backup-source-badge backup-source-badge--steam' };
    default:
      return { label: 'No saves', className: 'backup-source-badge backup-source-badge--none' };
  }
}

export function formatTimestamp(epochSecs: number | null): string {
  if (!epochSecs) return 'Never synced';
  return new Date(epochSecs * 1000).toLocaleString();
}

export function formatRelativeTime(epochSecs: number | null): string {
  if (!epochSecs) return 'Unknown time';
  const deltaSecs = Math.max(0, Math.floor(Date.now() / 1000) - epochSecs);
  if (deltaSecs < 60) return 'just now';
  if (deltaSecs < 3600) return `${Math.floor(deltaSecs / 60)}m ago`;
  if (deltaSecs < 86400) return `${Math.floor(deltaSecs / 3600)}h ago`;
  if (deltaSecs < 86400 * 30) return `${Math.floor(deltaSecs / 86400)}d ago`;
  return new Date(epochSecs * 1000).toLocaleDateString();
}

export function cloudStatusPillMeta(
  status: CloudSyncStatus,
  hasRemoteRecord = false
): { label: string; className: string } | null {
  switch (status) {
    case 'upToDate':
      return { label: 'Up to date', className: 'backup-status-pill backup-status-pill--upToDate' };
    case 'cloudNewer':
      return { label: 'Cloud newer ↓', className: 'backup-status-pill backup-status-pill--cloudNewer' };
    case 'localOnly':
      return {
        label: hasRemoteRecord ? 'Local newer ↑' : 'Local only ↑',
        className: 'backup-status-pill backup-status-pill--localOnly',
      };
    case 'conflict':
      return { label: 'Conflict !', className: 'backup-status-pill backup-status-pill--conflict' };
    default:
      return null;
  }
}

export function formatRemoteMetaSubtitle(remote: RemoteAppStatus): string | null {
  if (!remote.remoteUpdatedAt) return null;
  const parts: string[] = [];
  const host = remote.remoteMachineName?.trim() || remote.remoteMachineId?.trim();
  if (host) parts.push(host);
  parts.push(formatRelativeTime(remote.remoteUpdatedAt));
  if (typeof remote.remoteTotalBytes === 'number' && Number.isFinite(remote.remoteTotalBytes)) {
    parts.push(formatKilobytes(remote.remoteTotalBytes));
  } else if (remote.hasRemoteArtifacts) {
    parts.push('Lua / Manifests');
  }
  return parts.join(' · ');
}

export function describeToolState(tool: ExternalToolStatus): string {
  switch (tool.state) {
    case 'ready':
      return tool.installedVersion ? `Ready (${tool.installedVersion})` : 'Ready';
    case 'outdated':
      return 'Update required';
    case 'corrupted':
      return 'Reinstall required';
    default:
      return 'Not installed';
  }
}
