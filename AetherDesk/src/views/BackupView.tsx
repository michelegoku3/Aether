import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getSettings, type AppSettings } from '../hooks/useSettings';
import { useCloudSaves } from '../hooks/useCloudSaves';
import { CloudConflictModal } from '../modals/CloudConflictModal';
import { ExternalToolInstallModal } from '../modals/ExternalToolInstallModal';
import { SteamCloseConfirmModal } from '../modals/SteamCloseConfirmModal';
import { ModalShell } from '../ui/ModalShell';
import { getCachedCover } from '../ui/coverCache';
import { FolderIcon, RefreshIcon } from '../ui/icons';
import type { ExternalToolStatus } from '../types/externalTools';
import {
  CLOUD_SYNC_BATCH_PROGRESS_EVENT,
  CLOUD_TRANSFER_PROGRESS_EVENT,
  type BackupGameEntry,
  type CloudProviderConfig,
  type CloudProviderId,
  type CloudStatusSnapshot,
  type CloudSyncBatchProgress,
  type CloudSyncScopeOverride,
  type CloudSyncStatus,
  type CloudTransferProgress,
  type RemoteAppStatus,
  type SafetyBackupInfo,
  type SavePathSource,
} from '../types/cloud';
import {
  cloudCancelAuth,
  cloudCancelSync,
  cloudConfigureProvider,
  cloudDisconnectProvider,
  cloudExportBackupArchive,
  cloudGetStatus,
  cloudImportBackupArchive,
  cloudListBackupGames,
  cloudOpenBackupRoot,
  cloudOpenSaveFolder,
  cloudPickSaveFolder,
  cloudSetCustomSavePaths,
  cloudSetGameExcluded,
  cloudSyncAll,
  cloudTestConnection,
} from '../util/cloudApi';
import { isCancelledError, toErrorMessage } from '../util/errors';
import { toast } from '../ui/toastStore';

export interface BackupViewProps {
  onSettingsUpdated?: (settings: AppSettings) => void;
}

type BackupTab = 'games' | 'setup';
type GamesFilter = 'all' | 'withSaves' | 'noSaves' | 'conflicts';

const PROVIDER_OPTIONS: Array<{ id: Exclude<CloudProviderId, 'local'>; label: string }> = [
  { id: 'drive', label: 'Google Drive' },
  { id: 'oneDrive', label: 'OneDrive' },
  { id: 'dropbox', label: 'Dropbox' },
  { id: 's3', label: 'S3 / Cloudflare R2' },
  { id: 'webdav', label: 'WebDAV' },
];

const BACKUP_HINT_DISMISSED_KEY = 'aether_backup_hint_dismissed';

const GAMES_FILTER_ORDER: readonly GamesFilter[] = ['all', 'withSaves', 'noSaves', 'conflicts'];

function nextGamesFilter(current: GamesFilter): GamesFilter {
  const idx = GAMES_FILTER_ORDER.indexOf(current);
  return GAMES_FILTER_ORDER[(idx + 1) % GAMES_FILTER_ORDER.length];
}

function gamesFilterLabel(filter: GamesFilter, conflictCount: number): string {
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

function normalizeProviderId(raw: string): Exclude<CloudProviderId, 'local'> {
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

function buildBackupThumbCandidates(appId: number, imageUrl?: string | null): string[] {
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

const BackupGameThumb = memo(function BackupGameThumb({
  appId,
  imageUrl,
}: {
  appId: number;
  imageUrl?: string | null;
}) {
  const candidates = useMemo(() => buildBackupThumbCandidates(appId, imageUrl), [appId, imageUrl]);
  const [candidateIndex, setCandidateIndex] = useState(0);

  useEffect(() => {
    setCandidateIndex(0);
  }, [appId, imageUrl]);

  const currentSrc = candidates[candidateIndex];
  if (!currentSrc) {
    return <div className="dlc-row-thumb dlc-row-thumb--empty">GAME</div>;
  }

  return (
    <img
      className="dlc-row-thumb"
      src={currentSrc}
      alt=""
      loading="lazy"
      onError={() => setCandidateIndex((prev) => prev + 1)}
    />
  );
});

function saveSourceMeta(source: SavePathSource): { label: string; className: string } {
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

function formatMegabytes(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function formatKilobytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return formatMegabytes(bytes);
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${bytes} B`;
}

function formatSpeed(bps: number): string {
  if (bps >= 1024 * 1024) {
    return `${(bps / (1024 * 1024)).toFixed(1)} MB/s`;
  }
  if (bps >= 1024) {
    return `${(bps / 1024).toFixed(0)} KB/s`;
  }
  return `${bps} B/s`;
}

function formatTimestamp(epochSecs: number | null): string {
  if (!epochSecs) return 'Never synced';
  return new Date(epochSecs * 1000).toLocaleString();
}

function formatRelativeTime(epochSecs: number | null): string {
  if (!epochSecs) return 'Unknown time';
  const deltaSecs = Math.max(0, Math.floor(Date.now() / 1000) - epochSecs);
  if (deltaSecs < 60) return 'just now';
  if (deltaSecs < 3600) return `${Math.floor(deltaSecs / 60)}m ago`;
  if (deltaSecs < 86400) return `${Math.floor(deltaSecs / 3600)}h ago`;
  if (deltaSecs < 86400 * 30) return `${Math.floor(deltaSecs / 86400)}d ago`;
  return new Date(epochSecs * 1000).toLocaleDateString();
}

function cloudStatusPillMeta(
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

function formatRemoteMetaSubtitle(remote: RemoteAppStatus): string | null {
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

function describeToolState(tool: ExternalToolStatus): string {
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

export const BackupView = memo(function BackupView({ onSettingsUpdated }: BackupViewProps) {
  const [status, setStatus] = useState<CloudStatusSnapshot | null>(null);
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [games, setGames] = useState<BackupGameEntry[]>([]);
  const [loadingGames, setLoadingGames] = useState(false);
  const [activeTab, setActiveTab] = useState<BackupTab>('games');
  const userSelectedTabRef = useRef(false);

  const [toolInstallTarget, setToolInstallTarget] = useState<ExternalToolStatus | null>(null);

  const [searchQuery, setSearchQuery] = useState('');
  const [gamesFilter, setGamesFilter] = useState<GamesFilter>('all');
  const [bannerDismissed, setBannerDismissed] = useState(() => {
    try {
      return localStorage.getItem(BACKUP_HINT_DISMISSED_KEY) === '1';
    } catch {
      return false;
    }
  });
  const [openMenuAppId, setOpenMenuAppId] = useState<number | null>(null);
  const autoCheckedCloudRef = useRef(false);

  const [selectedProvider, setSelectedProvider] = useState<Exclude<CloudProviderId, 'local'>>('drive');
  const [remotePath, setRemotePath] = useState('AetherCloud');
  const [authorizing, setAuthorizing] = useState(false);
  const [testing, setTesting] = useState(false);
  const [disconnecting, setDisconnecting] = useState(false);
  const [transferringArchive, setTransferringArchive] = useState<'import' | 'export' | null>(null);
  const [syncingAll, setSyncingAll] = useState(false);
  const [cancellingSync, setCancellingSync] = useState(false);
  const [batchProgress, setBatchProgress] = useState<CloudSyncBatchProgress | null>(null);
  const [transferProgress, setTransferProgress] = useState<CloudTransferProgress | null>(null);
  const settingsWriteQueueRef = useRef<Promise<void>>(Promise.resolve());
  const userEditedProviderRef = useRef(false);

  // Per-game modals: custom path & safety snapshots
  const [pathsModalGame, setPathsModalGame] = useState<BackupGameEntry | null>(null);
  const [draftCustomPath, setDraftCustomPath] = useState('');
  const [savingPaths, setSavingPaths] = useState(false);

  const [safetyModalGame, setSafetyModalGame] = useState<BackupGameEntry | null>(null);
  const [safetySnapshots, setSafetySnapshots] = useState<SafetyBackupInfo[]>([]);
  const [loadingSafety, setLoadingSafety] = useState(false);

  const [excludeModalGame, setExcludeModalGame] = useState<BackupGameEntry | null>(null);
  const [deleteExcludedBackup, setDeleteExcludedBackup] = useState(false);
  const [updatingExcluded, setUpdatingExcluded] = useState(false);

  // Google Drive optional custom OAuth client fields
  const [driveClientId, setDriveClientId] = useState('');
  const [driveClientSecret, setDriveClientSecret] = useState('');

  // S3 / R2 fields
  const [s3Endpoint, setS3Endpoint] = useState('');
  const [s3Region, setS3Region] = useState('');
  const [s3Bucket, setS3Bucket] = useState('');
  const [s3AccessKey, setS3AccessKey] = useState('');
  const [s3SecretKey, setS3SecretKey] = useState('');

  // WebDAV fields
  const [webdavUrl, setWebdavUrl] = useState('');
  const [webdavVendor, setWebdavVendor] = useState('');
  const [webdavUser, setWebdavUser] = useState('');
  const [webdavPass, setWebdavPass] = useState('');

  const showToast = useCallback((message: string, type: 'success' | 'error' | 'info') => {
    toast.show(message, type, { replaceKey: 'backup-status' });
  }, []);

  const cloud = useCloudSaves(showToast);

  const refreshGames = useCallback(async () => {
    setLoadingGames(true);
    try {
      const list = await cloudListBackupGames();
      setGames(list);
    } catch {
      // Keep previous list if backend catalog cannot be read.
    } finally {
      setLoadingGames(false);
    }
  }, []);

  const refreshAll = useCallback(async (): Promise<CloudStatusSnapshot | null> => {
    const [statusResult, settingsResult, gamesResult] = await Promise.allSettled([
      cloudGetStatus(),
      getSettings(),
      cloudListBackupGames(),
    ]);
    let snap: CloudStatusSnapshot | null = null;
    if (statusResult.status === 'fulfilled') {
      snap = statusResult.value;
      setStatus(snap);
      if (!userSelectedTabRef.current) {
        setActiveTab(snap.setupState === 'ready' ? 'games' : 'setup');
      }
      if (snap.activeBatch?.active) {
        setSyncingAll(true);
        setBatchProgress(snap.activeBatch);
      }
    }
    if (settingsResult.status === 'fulfilled') {
      const loaded = settingsResult.value;
      setSettings(loaded);
      setRemotePath(String(loaded.cloud_remote_path || 'AetherCloud'));
    }
    if (gamesResult.status === 'fulfilled') {
      setGames(gamesResult.value);
    }
    return snap;
  }, []);

  const refreshEverything = useCallback(async (): Promise<CloudStatusSnapshot | null> => {
    const snap = await refreshAll();
    const isReady = Boolean(
      snap && snap.ludusavi.state === 'ready' && snap.rclone.state === 'ready' && snap.provider.trim()
    );
    if (isReady) {
      await cloud.refreshRemoteStatus();
    }
    return snap;
  }, [cloud.refreshRemoteStatus, refreshAll]);

  useEffect(() => {
    void refreshAll();
  }, [refreshAll]);

  const configuredProvider = String(settings?.cloud_provider || status?.provider || '').trim();
  const remoteName = String(settings?.cloud_remote_name || status?.remoteName || 'aether-cloud');

  useEffect(() => {
    if (!configuredProvider || authorizing || userEditedProviderRef.current) return;
    setSelectedProvider(normalizeProviderId(configuredProvider));
  }, [configuredProvider, authorizing]);

  useEffect(() => {
    let active = true;
    const unlisteners: Array<() => void> = [];

    const register = <T,>(eventName: string, handler: (payload: T) => void) => {
      void listen<T>(eventName, (event) => {
        if (!active) return;
        handler(event.payload);
      })
        .then((fn) => {
          if (active) unlisteners.push(fn);
          else fn();
        })
        .catch(() => {});
    };

    register<CloudSyncBatchProgress>(CLOUD_SYNC_BATCH_PROGRESS_EVENT, (payload) => {
      if (payload.active) {
        setSyncingAll(true);
        setBatchProgress(payload);
      } else {
        setSyncingAll(false);
        setCancellingSync(false);
        setBatchProgress(null);
        setTransferProgress(null);
        void refreshEverything();
      }
    });

    register<CloudTransferProgress>(CLOUD_TRANSFER_PROGRESS_EVENT, (payload) => {
      setTransferProgress(payload);
    });

    return () => {
      active = false;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, [refreshEverything]);

  const persistCloudPatch = useCallback(
    (patch: Partial<AppSettings>) => {
      setSettings((prev) => (prev ? { ...prev, ...patch } : prev));
      settingsWriteQueueRef.current = settingsWriteQueueRef.current
        .then(async () => {
          const current = await getSettings();
          const next: AppSettings = { ...current, ...patch };
          const saved = await invoke<AppSettings>('save_settings', { settings: next, base: current });
          setSettings((prev) => (prev ? { ...saved, ...patch } : saved));
          onSettingsUpdated?.(saved);
          const scopeChanged =
            'cloud_include_saves' in patch ||
            'cloud_include_achievements' in patch ||
            'cloud_include_playtime' in patch ||
            'cloud_include_lua_manifests' in patch;
          if (scopeChanged && (saved.cloud_provider ?? '').trim().length > 0) {
            void cloud.refreshRemoteStatus();
          }
        })
        .catch(async (err) => {
          showToast(toErrorMessage(err), 'error');
          try {
            const latest = await getSettings();
            setSettings(latest);
          } catch {
            // Keep current state if settings cannot be reloaded.
          }
        });
    },
    [onSettingsUpdated, showToast, cloud.refreshRemoteStatus]
  );

  const handleToolInstalled = async () => {
    setToolInstallTarget(null);
    await refreshAll();
  };

  const buildProviderConfig = (): CloudProviderConfig => {
    switch (selectedProvider) {
      case 'drive': {
        const clientId = driveClientId.trim();
        const clientSecret = driveClientSecret.trim();
        return {
          provider: 'drive',
          ...(clientId ? { clientId } : {}),
          ...(clientSecret ? { clientSecret } : {}),
        };
      }
      case 'oneDrive':
        return { provider: 'oneDrive' };
      case 'dropbox':
        return { provider: 'dropbox' };
      case 's3':
        return {
          provider: 's3',
          endpoint: s3Endpoint.trim(),
          region: s3Region.trim() || null,
          access_key_id: s3AccessKey.trim(),
          secret_access_key: s3SecretKey.trim(),
          bucket: s3Bucket.trim(),
        };
      case 'webdav':
        return {
          provider: 'webdav',
          url: webdavUrl.trim(),
          vendor: webdavVendor.trim() || null,
          user: webdavUser.trim(),
          pass: webdavPass,
        };
    }
  };

  const handleConnectProvider = async () => {
    setAuthorizing(true);
    try {
      const snap = await cloudConfigureProvider({
        config: buildProviderConfig(),
        remoteName: remoteName || 'aether-cloud',
        remotePath: remotePath.trim() || 'AetherCloud',
      });
      setStatus(snap);
      userEditedProviderRef.current = false;
      try {
        const refreshed = await getSettings();
        setSettings(refreshed);
        setRemotePath(String(refreshed.cloud_remote_path || snap.remotePath || 'AetherCloud'));
        onSettingsUpdated?.(refreshed);
      } catch {
        // Keep snapshot state if settings refresh fails.
      }
      showToast('Cloud provider connected and verified.', 'success');
      void cloud.refreshRemoteStatus();
    } catch (err) {
      if (isCancelledError(err)) {
        return;
      }
      showToast(toErrorMessage(err), 'error');
    } finally {
      setAuthorizing(false);
    }
  };

  const handleCancelAuth = async () => {
    try {
      await cloudCancelAuth();
      showToast('Authorization cancelled.', 'success');
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    } finally {
      setAuthorizing(false);
    }
  };

  const handleTestConnection = async () => {
    setTesting(true);
    try {
      await cloudTestConnection();
      showToast('Cloud connection verified.', 'success');
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    } finally {
      setTesting(false);
    }
  };

  const handleDisconnectProvider = async () => {
    setDisconnecting(true);
    try {
      const snap = await cloudDisconnectProvider();
      setStatus(snap);
      userEditedProviderRef.current = false;
      try {
        const refreshed = await getSettings();
        setSettings(refreshed);
        onSettingsUpdated?.(refreshed);
      } catch {
        // Keep snapshot state if settings refresh fails.
      }
      showToast('Cloud provider disconnected. Local backups remain active.', 'info');
      void cloud.refreshRemoteStatus();
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    } finally {
      setDisconnecting(false);
    }
  };

  const handleOpenBackupRoot = async () => {
    try {
      await cloudOpenBackupRoot();
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    }
  };

  const handleExportBackup = async () => {
    setTransferringArchive('export');
    try {
      const report = await cloudExportBackupArchive();
      if (report) {
        showToast(`Exported ${report.fileCount} file(s) (${formatKilobytes(report.archiveBytes)}).`, 'success');
      }
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    } finally {
      setTransferringArchive(null);
    }
  };

  const handleImportBackup = async () => {
    setTransferringArchive('import');
    try {
      const report = await cloudImportBackupArchive();
      if (report) {
        await refreshEverything();
        showToast(`Imported ${report.fileCount} file(s) (${formatKilobytes(report.archiveBytes)}).`, 'success');
      }
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    } finally {
      setTransferringArchive(null);
    }
  };

  const handleCancelSync = async () => {
    setCancellingSync(true);
    try {
      await cloudCancelSync();
      showToast('Cloud sync cancelled.', 'info');
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
      setCancellingSync(false);
    }
  };

  const handleSyncAll = async () => {
    setSyncingAll(true);
    setCancellingSync(false);
    setTransferProgress(null);
    try {
      const results = await cloudSyncAll();
      await refreshEverything();
      if (results.length === 0) {
        showToast('No managed games found to sync.', 'info');
      } else {
        const failed = results.filter((r) => r.phase === 'failed').length;
        const conflicts = results.filter((r) => r.phase === 'conflict').length;
        const synced = results.length - failed - conflicts;
        if (failed > 0 || conflicts > 0) {
          showToast(
            `Synced ${synced}/${results.length} game(s) (${conflicts} ${conflicts === 1 ? 'conflict' : 'conflicts'}, ${failed} failed).`,
            'error'
          );
        } else {
          showToast(`Synced ${synced} game(s) to cloud.`, 'success');
        }
      }
    } catch (err) {
      if (isCancelledError(err)) {
        showToast('Cloud sync cancelled.', 'info');
        await refreshEverything();
        return;
      }
      showToast(toErrorMessage(err), 'error');
    } finally {
      setSyncingAll(false);
      setCancellingSync(false);
      setBatchProgress(null);
      setTransferProgress(null);
    }
  };

  const cloudIncludeSaves = settings?.cloud_include_saves !== false;
  const cloudIncludeAchievements = settings?.cloud_include_achievements !== false;
  const cloudIncludePlaytime = settings?.cloud_include_playtime !== false;
  const cloudIncludeLuaManifests = settings?.cloud_include_lua_manifests !== false;

  const activeScope: CloudSyncScopeOverride = useMemo(
    () => ({
      includeSaves: cloudIncludeSaves,
      includeAchievements: cloudIncludeAchievements,
      includePlaytime: cloudIncludePlaytime,
      includeLuaManifests: cloudIncludeLuaManifests,
    }),
    [cloudIncludeSaves, cloudIncludeAchievements, cloudIncludePlaytime, cloudIncludeLuaManifests]
  );

  const handleGameBackup = async (entry: BackupGameEntry) => {
    setCancellingSync(false);
    await cloud.backupGame(entry.appId, activeScope);
    await refreshEverything();
  };

  const handleGameRestore = async (entry: BackupGameEntry) => {
    setCancellingSync(false);
    await cloud.restoreGame(entry.appId, { scopeOverride: activeScope });
    await refreshEverything();
  };

  const handleGameSmartSync = async (entry: BackupGameEntry) => {
    setCancellingSync(false);
    await cloud.smartSyncGame(entry.appId, { scopeOverride: activeScope });
    await refreshEverything();
  };

  const handleOpenSaveFolder = async (entry: BackupGameEntry) => {
    try {
      await cloudOpenSaveFolder(entry.appId);
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    }
  };

  const openPathsModal = (entry: BackupGameEntry) => {
    setPathsModalGame(entry);
    setDraftCustomPath(entry.customSavePaths[0] ?? '');
  };

  const handlePickCustomFolder = async () => {
    try {
      const folder = await cloudPickSaveFolder();
      if (!folder) return;
      const trimmed = folder.trim();
      if (!trimmed) return;
      setDraftCustomPath(trimmed);
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    }
  };

  const handleSaveCustomPaths = async () => {
    if (!pathsModalGame) return;
    setSavingPaths(true);
    try {
      const trimmed = draftCustomPath.trim();
      const saved = await cloudSetCustomSavePaths(pathsModalGame.appId, trimmed ? [trimmed] : []);
      setPathsModalGame(null);
      await refreshGames();
      showToast(
        saved.length > 0
          ? `Saved custom save path for ${pathsModalGame.name}.`
          : `Cleared custom save path for ${pathsModalGame.name} (automatic detection active).`,
        'success'
      );
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    } finally {
      setSavingPaths(false);
    }
  };

  const openSafetyModal = async (entry: BackupGameEntry) => {
    setSafetyModalGame(entry);
    setLoadingSafety(true);
    try {
      const list = await cloud.loadSafetyBackups(entry.appId);
      setSafetySnapshots(list);
    } finally {
      setLoadingSafety(false);
    }
  };

  const handleRestoreSafetySnapshot = async (snapshotId: string) => {
    if (!safetyModalGame) return;
    const ok = await cloud.restoreSafetyBackup(safetyModalGame.appId, snapshotId, false);
    if (ok) {
      setSafetyModalGame(null);
      await refreshEverything();
    }
  };

  const openExcludeModal = (entry: BackupGameEntry) => {
    setExcludeModalGame(entry);
    setDeleteExcludedBackup(false);
  };

  const handleConfirmExclude = async () => {
    if (!excludeModalGame) return;
    setUpdatingExcluded(true);
    try {
      await cloudSetGameExcluded(excludeModalGame.appId, true, deleteExcludedBackup);
      const name = excludeModalGame.name;
      setExcludeModalGame(null);
      await refreshEverything();
      showToast(
        deleteExcludedBackup
          ? `Excluded ${name} and deleted its save backup.`
          : `Excluded ${name} from automatic and batch backups.`,
        'info'
      );
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    } finally {
      setUpdatingExcluded(false);
    }
  };

  const handleIncludeGame = async (entry: BackupGameEntry) => {
    setUpdatingExcluded(true);
    try {
      await cloudSetGameExcluded(entry.appId, false, false);
      await refreshEverything();
      showToast(`Included ${entry.name} in backups again.`, 'success');
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    } finally {
      setUpdatingExcluded(false);
    }
  };

  const handleDismissBanner = () => {
    setBannerDismissed(true);
    try {
      localStorage.setItem(BACKUP_HINT_DISMISSED_KEY, '1');
    } catch {
      // Ignore storage errors in restricted environments.
    }
  };

  const isOAuth = selectedProvider === 'drive' || selectedProvider === 'oneDrive' || selectedProvider === 'dropbox';
  const isSelectedProviderConnected = Boolean(
    configuredProvider && normalizeProviderId(configuredProvider) === selectedProvider
  );
  const toolsReady = status?.ludusavi.state === 'ready' && status?.rclone.state === 'ready';
  const cloudReady = Boolean(toolsReady && configuredProvider);
  const cloudAutoSyncOnExit = settings?.cloud_auto_sync_on_exit !== false;
  const safetyRetention = settings?.cloud_safety_retention ?? 5;
  const anySyncBusy = syncingAll || cloud.busy;
  const activeTransfer = transferProgress ?? cloud.progress;
  const allGames = useMemo<BackupGameEntry[]>(() => {
    const localIds = new Set(games.map((g) => g.appId));
    const remoteOnly: BackupGameEntry[] = [];
    for (const remote of Object.values(cloud.remoteStatusByApp)) {
      if (localIds.has(remote.appId)) continue;
      if (!remote.remoteSha256 && !remote.hasRemoteArtifacts && remote.status !== 'cloudNewer') continue;
      remoteOnly.push({
        appId: remote.appId,
        name: remote.remoteGameName?.trim() || `App ${remote.appId}`,
        saveSource: 'none',
        resolvedPaths: [],
        customSavePaths: [],
        ludusaviGameName: remote.remoteGameName ?? null,
        lastSyncedAt: null,
        lastDirection: null,
        pendingConflict: null,
        hasLocalLua: false,
        hasLocalAchievements: false,
        localBackupBytes: null,
        localBackupUpdatedAt: null,
        imageUrl: null,
        excluded: false,
      });
    }
    return remoteOnly.length > 0 ? [...games, ...remoteOnly] : games;
  }, [games, cloud.remoteStatusByApp]);

  const needsInitialSync = useMemo(() => {
    if (!toolsReady || allGames.length === 0 || anySyncBusy) return false;
    if (cloudReady) {
      return allGames.every((g) => g.lastSyncedAt === null);
    }
    return allGames.every((g) => g.lastSyncedAt === null && !g.localBackupUpdatedAt);
  }, [toolsReady, allGames, anySyncBusy, cloudReady]);

  useEffect(() => {
    if (!cloudReady || autoCheckedCloudRef.current) return;
    autoCheckedCloudRef.current = true;
    void cloud.refreshRemoteStatus();
  }, [cloudReady, cloud.refreshRemoteStatus]);

  useEffect(() => {
    if (openMenuAppId === null) return;
    const handlePointerDown = (event: MouseEvent) => {
      const target = event.target as HTMLElement | null;
      if (target?.closest('.backup-overflow-wrap')) return;
      setOpenMenuAppId(null);
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setOpenMenuAppId(null);
      }
    };
    document.addEventListener('mousedown', handlePointerDown);
    window.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handlePointerDown);
      window.removeEventListener('keydown', handleKeyDown);
    };
  }, [openMenuAppId]);

  const providerDisabledTitle = !configuredProvider ? 'Connect a cloud provider in Setup first' : undefined;

  const conflictCount = useMemo(() => allGames.filter((g) => g.pendingConflict !== null).length, [allGames]);

  const totalLocalBackupBytes = useMemo(
    () => allGames.reduce((sum, g) => sum + (g.localBackupBytes ?? 0), 0),
    [allGames]
  );

  const filteredGames = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    const list = allGames.filter((g) => {
      if (gamesFilter === 'withSaves' && g.saveSource === 'none') return false;
      if (gamesFilter === 'noSaves' && g.saveSource !== 'none') return false;
      if (gamesFilter === 'conflicts' && !g.pendingConflict) return false;
      if (!q) return true;
      return g.name.toLowerCase().includes(q) || String(g.appId).includes(q);
    });
    const priorityRank = (g: BackupGameEntry): number => {
      if (g.excluded) return 3;
      if (g.pendingConflict) return 0;
      const remoteStatus = cloud.remoteStatusByApp[g.appId]?.status;
      if (remoteStatus === 'conflict') return 0;
      if (remoteStatus === 'cloudNewer') return 1;
      return 2;
    };
    return [...list].sort((a, b) => {
      const rankDiff = priorityRank(a) - priorityRank(b);
      if (rankDiff !== 0) return rankDiff;
      return a.name.toLowerCase().localeCompare(b.name.toLowerCase()) || a.appId - b.appId;
    });
  }, [allGames, gamesFilter, searchQuery, cloud.remoteStatusByApp]);

  const conflictGameName = useMemo(() => {
    if (!cloud.conflict) return undefined;
    return allGames.find((g) => g.appId === cloud.conflict?.appId)?.name;
  }, [cloud.conflict, allGames]);

  return (
    <div className="settings-view backup-view">
      <div className="settings-header">
        <h1 className="settings-title">Backup</h1>
        <p className="settings-subtitle">
          Back up and restore game saves, achievements, playtime, and Aether manifests across your PCs.
        </p>
      </div>
      <div className="settings-separator"></div>

      {status === null ? (
        <div className="dlc-modal-center backup-loading-state">
          <p className="dlc-modal-muted">Checking backup tools...</p>
        </div>
      ) : !toolsReady ? (
        <div className="backup-gate-wrap">
          <div className="backup-gate-card">
            <h2 className="backup-gate-title">Backup Tools required</h2>
            <p className="backup-gate-copy">
              Backup requires <strong>Ludusavi</strong> to detect and archive game saves and <strong>rclone</strong> to
              sync them with your cloud storage.
            </p>
            <div className="backup-gate-tools">
              {[status.ludusavi, status.rclone].map((tool) => (
                <div className="backup-gate-tool-row" key={tool.toolId}>
                  <span className="backup-gate-tool-name">{tool.displayName}</span>
                  {tool.state === 'ready' ? (
                    <span className="backup-gate-tool-state backup-gate-tool-state--ready">
                      {describeToolState(tool)}
                    </span>
                  ) : (
                    <button
                      type="button"
                      className="panel-btn backup-gate-install-btn"
                      aria-label={`Install ${tool.displayName}`}
                      onClick={() => setToolInstallTarget(tool)}
                    >
                      Install
                    </button>
                  )}
                </div>
              ))}
            </div>
          </div>
        </div>
      ) : (
        <div className="settings-form backup-content">
          <div className="version-tabs backup-tabs" role="tablist" aria-label="Backup sections">
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === 'setup'}
              className={`version-tab${activeTab === 'setup' ? ' active' : ''}`}
              onClick={() => {
                userSelectedTabRef.current = true;
                setActiveTab('setup');
              }}
            >
              Setup
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === 'games'}
              className={`version-tab${activeTab === 'games' ? ' active' : ''}`}
              onClick={() => {
                userSelectedTabRef.current = true;
                setActiveTab('games');
              }}
            >
              Games
            </button>
          </div>

          {activeTab === 'games' && (
            <div className="backup-games-panel">
              {anySyncBusy && (
                <div className="backup-progress-panel">
                  <div className="backup-progress-header">
                    <span>
                      {batchProgress
                        ? `Syncing ${batchProgress.completed}/${batchProgress.total}` +
                          (batchProgress.currentAppId ? ` — App ${batchProgress.currentAppId}` : '') +
                          ` · ${batchProgress.currentStage}`
                        : cloud.activeAppId
                          ? `Syncing App ${cloud.activeAppId}...`
                          : 'Syncing to cloud...'}
                    </span>
                    <span className="backup-progress-stats">
                      {activeTransfer && activeTransfer.totalBytes > 0
                        ? `${formatMegabytes(activeTransfer.transferredBytes)} / ${formatMegabytes(activeTransfer.totalBytes)}${
                            activeTransfer.speedBps > 0 ? ` · ${formatSpeed(activeTransfer.speedBps)}` : ''
                          }`
                        : '\u00A0'}
                    </span>
                  </div>
                  <div className="tool-install-progress-track">
                    <div
                      className="tool-install-progress-bar"
                      style={{
                        width: `${
                          activeTransfer && activeTransfer.totalBytes > 0
                            ? Math.min(
                                100,
                                Math.round((activeTransfer.transferredBytes / activeTransfer.totalBytes) * 100)
                              )
                            : batchProgress && batchProgress.total > 0
                              ? Math.min(100, Math.round((batchProgress.completed / batchProgress.total) * 100))
                              : 0
                        }%`,
                      }}
                    />
                  </div>
                </div>
              )}

              <div className="dlc-toolbar backup-games-toolbar">
                <input
                  type="text"
                  aria-label="Search backup games"
                  className="dlc-search-input"
                  placeholder="Search games by name or App ID..."
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                />
                <button
                  type="button"
                  aria-label={`Filter: ${gamesFilterLabel(gamesFilter, conflictCount)}`}
                  title={`Filter: ${gamesFilterLabel(gamesFilter, conflictCount)} (click to cycle)`}
                  className={`dlc-toolbar-btn backup-toolbar-fixed-btn${
                    gamesFilter !== 'all' ? ' dlc-toolbar-btn--active' : ''
                  }`}
                  onClick={() => setGamesFilter((prev) => nextGamesFilter(prev))}
                >
                  {gamesFilterLabel(gamesFilter, conflictCount)}
                </button>
                {anySyncBusy ? (
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-danger backup-toolbar-primary backup-toolbar-fixed-btn"
                    disabled={cancellingSync}
                    onClick={() => void handleCancelSync()}
                  >
                    {cancellingSync ? 'Cancelling...' : 'Cancel'}
                  </button>
                ) : (
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-primary backup-toolbar-primary backup-toolbar-fixed-btn"
                    disabled={anySyncBusy || authorizing || !toolsReady}
                    onClick={() => void handleSyncAll()}
                  >
                    {cloudReady ? 'Sync All' : 'Backup All'}
                  </button>
                )}
                <button
                  type="button"
                  className="dlc-toolbar-icon-btn"
                  title={cloudReady ? 'Refresh games and check cloud' : 'Refresh'}
                  aria-label="Refresh"
                  disabled={loadingGames || cloud.checkingCloud}
                  onClick={() => {
                    void refreshGames();
                    if (cloudReady && !anySyncBusy) {
                      void cloud.refreshRemoteStatus();
                    }
                  }}
                >
                  <RefreshIcon size={15} />
                </button>
              </div>

              <div className="backup-section-header-row">
                <span className="backup-section-header-spacer" aria-hidden="true" />
                <h4 className="ach-section-header dlc-section-header">MANAGED GAMES ({filteredGames.length})</h4>
                <span className="backup-total-size">
                  {totalLocalBackupBytes > 0 ? `Local backups: ${formatKilobytes(totalLocalBackupBytes)}` : ''}
                </span>
              </div>

              {filteredGames.length === 0 ? (
                <div className="dlc-modal-center dlc-list-empty">
                  <p className="dlc-modal-muted">
                    {allGames.length === 0
                      ? 'No managed games found in Steam yet.'
                      : 'No games match the current search or filter.'}
                  </p>
                </div>
              ) : (
                <div className="dlc-list backup-games-list">
                  {filteredGames.map((entry) => {
                    const remoteStatus = cloud.remoteStatusByApp[entry.appId];
                    const isCloudOnly = !entry.hasLocalLua && Boolean(remoteStatus);
                    const badge = isCloudOnly
                      ? { label: 'Cloud only', className: 'backup-source-badge backup-source-badge--steam' }
                      : saveSourceMeta(entry.saveSource);
                    const effectiveStatus: CloudSyncStatus = entry.pendingConflict
                      ? 'conflict'
                      : (remoteStatus?.status ?? 'unknown');
                    const hasRemoteRecord = Boolean(remoteStatus?.remoteUpdatedAt);
                    const statusPill = cloudStatusPillMeta(effectiveStatus, hasRemoteRecord);
                    const remoteSubtitle = remoteStatus ? formatRemoteMetaSubtitle(remoteStatus) : null;
                    const isRowBusy = cloud.activeAppId === entry.appId;
                    const isMenuOpen = openMenuAppId === entry.appId;
                    const pathsTooltip = entry.resolvedPaths.length > 0 ? entry.resolvedPaths.join('\n') : undefined;

                    const primaryLabel = isRowBusy
                      ? 'Working...'
                      : !cloudReady
                        ? 'Backup'
                        : effectiveStatus === 'cloudNewer'
                          ? 'Restore ↓'
                          : effectiveStatus === 'localOnly'
                            ? 'Backup ↑'
                            : 'Sync';

                    const isExcluded = Boolean(entry.excluded);
                    return (
                      <div
                        className={`dlc-row backup-game-row${isExcluded ? ' backup-game-row--excluded' : ''}`}
                        key={entry.appId}
                      >
                        <BackupGameThumb appId={entry.appId} imageUrl={entry.imageUrl} />
                        <div className="dlc-row-info">
                          <div className="dlc-row-title">{entry.name}</div>
                          <div className="dlc-row-sub">
                            <span>{entry.appId}</span>
                            <span>·</span>
                            {isExcluded ? (
                              <span>Excluded from automatic and batch backups</span>
                            ) : (
                              <>
                                {typeof entry.localBackupBytes === 'number' && entry.localBackupBytes > 0 && (
                                  <>
                                    <span>Local {formatKilobytes(entry.localBackupBytes)}</span>
                                    <span>·</span>
                                  </>
                                )}
                                {remoteSubtitle ? (
                                  <span
                                    title={
                                      remoteStatus?.remoteUpdatedAt
                                        ? formatTimestamp(remoteStatus.remoteUpdatedAt)
                                        : undefined
                                    }
                                  >
                                    {remoteSubtitle}
                                  </span>
                                ) : (
                                  <span>
                                    {entry.lastSyncedAt
                                      ? `Last ${entry.lastDirection ?? 'sync'}: ${formatTimestamp(entry.lastSyncedAt)}`
                                      : entry.localBackupUpdatedAt
                                        ? `Local backup: ${formatRelativeTime(entry.localBackupUpdatedAt)}`
                                        : 'Never synced'}
                                  </span>
                                )}
                              </>
                            )}
                          </div>
                        </div>

                        <div className="dlc-row-badges backup-row-badges">
                          {isExcluded ? (
                            <span className="dlc-status-pill dlc-status-pill--disabled">Excluded</span>
                          ) : (
                            <>
                              <span className={badge.className} title={pathsTooltip}>
                                {badge.label}
                              </span>
                              {statusPill && <span className={statusPill.className}>{statusPill.label}</span>}
                            </>
                          )}
                        </div>

                        <div className="backup-game-actions">
                          {isExcluded ? (
                            <button
                              type="button"
                              className="dlc-btn dlc-btn-ghost backup-row-action-btn"
                              disabled={anySyncBusy || updatingExcluded}
                              onClick={() => void handleIncludeGame(entry)}
                            >
                              Include
                            </button>
                          ) : entry.pendingConflict ? (
                            <button
                              type="button"
                              className="dlc-btn dlc-btn-danger backup-row-action-btn"
                              disabled={anySyncBusy}
                              onClick={() => cloud.openConflict(entry.pendingConflict!)}
                            >
                              Resolve !
                            </button>
                          ) : (
                            <button
                              type="button"
                              className="dlc-btn dlc-btn-primary backup-row-action-btn"
                              disabled={anySyncBusy || !toolsReady}
                              onClick={() => void handleGameSmartSync(entry)}
                            >
                              {primaryLabel}
                            </button>
                          )}
                          <div className="backup-overflow-wrap">
                            <button
                              type="button"
                              className="dlc-toolbar-icon-btn backup-overflow-trigger"
                              aria-label={`More actions for ${entry.name}`}
                              aria-haspopup="menu"
                              aria-expanded={isMenuOpen}
                              disabled={anySyncBusy}
                              onClick={() => setOpenMenuAppId((prev) => (prev === entry.appId ? null : entry.appId))}
                            >
                              ⋯
                            </button>
                            {isMenuOpen && (
                              <div className="backup-overflow-menu" role="menu">
                                {!isExcluded && (
                                  <button
                                    type="button"
                                    role="menuitem"
                                    className="backup-overflow-item"
                                    disabled={anySyncBusy || updatingExcluded}
                                    onClick={() => {
                                      setOpenMenuAppId(null);
                                      openExcludeModal(entry);
                                    }}
                                  >
                                    Exclude
                                  </button>
                                )}
                                <button
                                  type="button"
                                  role="menuitem"
                                  className="backup-overflow-item"
                                  disabled={anySyncBusy || !toolsReady || isExcluded}
                                  onClick={() => {
                                    setOpenMenuAppId(null);
                                    void handleGameBackup(entry);
                                  }}
                                >
                                  Force Backup
                                </button>
                                <button
                                  type="button"
                                  role="menuitem"
                                  className="backup-overflow-item"
                                  disabled={anySyncBusy || !toolsReady || isExcluded}
                                  onClick={() => {
                                    setOpenMenuAppId(null);
                                    void handleGameRestore(entry);
                                  }}
                                >
                                  Force Restore
                                </button>
                                {isExcluded && (
                                  <button
                                    type="button"
                                    role="menuitem"
                                    className="backup-overflow-item"
                                    disabled={anySyncBusy || updatingExcluded}
                                    onClick={() => {
                                      setOpenMenuAppId(null);
                                      void handleIncludeGame(entry);
                                    }}
                                  >
                                    Include
                                  </button>
                                )}
                                <button
                                  type="button"
                                  role="menuitem"
                                  className="backup-overflow-item"
                                  disabled={anySyncBusy || entry.resolvedPaths.length === 0}
                                  onClick={() => {
                                    setOpenMenuAppId(null);
                                    void handleOpenSaveFolder(entry);
                                  }}
                                >
                                  Open Folder
                                </button>
                                <button
                                  type="button"
                                  role="menuitem"
                                  className="backup-overflow-item"
                                  disabled={anySyncBusy}
                                  onClick={() => {
                                    setOpenMenuAppId(null);
                                    void openSafetyModal(entry);
                                  }}
                                >
                                  Safety Backups
                                </button>
                                <button
                                  type="button"
                                  role="menuitem"
                                  className="backup-overflow-item"
                                  disabled={anySyncBusy}
                                  onClick={() => {
                                    setOpenMenuAppId(null);
                                    openPathsModal(entry);
                                  }}
                                >
                                  Save Path
                                </button>
                              </div>
                            )}
                          </div>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}

          {activeTab === 'setup' && (
            <div className="backup-setup-panel">
              {needsInitialSync && !bannerDismissed && (
                <div className="dlc-busy-banner backup-setup-banner">
                  <span>
                    Local backups are now active and saves back up automatically on game exit. Go to Games and click{' '}
                    {cloudReady ? 'Sync All' : 'Backup All'} to back up all of your existing games right now.
                  </span>
                  <button
                    type="button"
                    className="backup-setup-banner-close"
                    aria-label="Dismiss notice"
                    onClick={handleDismissBanner}
                  >
                    ×
                  </button>
                </div>
              )}

              <div className="backup-setup-grid">
                <div className="backup-setup-card">
                  <div className="backup-setup-card-header">
                    <h3 className="backup-setup-card-title">What to Sync</h3>
                  </div>
                  <div className="backup-scope-grid">
                    <label
                      className={`backup-scope-chip${cloudIncludeLuaManifests ? ' backup-scope-chip--active' : ''}`}
                    >
                      <input
                        type="checkbox"
                        checked={cloudIncludeLuaManifests}
                        onChange={(e) => persistCloudPatch({ cloud_include_lua_manifests: e.target.checked })}
                      />
                      <span>Lua &amp; Manifests</span>
                    </label>
                    <label className={`backup-scope-chip${cloudIncludeSaves ? ' backup-scope-chip--active' : ''}`}>
                      <input
                        type="checkbox"
                        checked={cloudIncludeSaves}
                        onChange={(e) => persistCloudPatch({ cloud_include_saves: e.target.checked })}
                      />
                      <span>Game Saves</span>
                    </label>
                    <label
                      className={`backup-scope-chip${cloudIncludeAchievements ? ' backup-scope-chip--active' : ''}`}
                    >
                      <input
                        type="checkbox"
                        checked={cloudIncludeAchievements}
                        onChange={(e) => persistCloudPatch({ cloud_include_achievements: e.target.checked })}
                      />
                      <span>Achievements</span>
                    </label>
                    <label className={`backup-scope-chip${cloudIncludePlaytime ? ' backup-scope-chip--active' : ''}`}>
                      <input
                        type="checkbox"
                        checked={cloudIncludePlaytime}
                        onChange={(e) => persistCloudPatch({ cloud_include_playtime: e.target.checked })}
                      />
                      <span>Playtime</span>
                    </label>
                  </div>
                </div>

                <div className="backup-setup-card">
                  <div className="backup-setup-card-header">
                    <h3 className="backup-setup-card-title">Automation</h3>
                  </div>
                  <div className="backup-automation-rows">
                    <div className="settings-toggle-row" title="Automatically back up saves when a managed game exits">
                      <span className="settings-toggle-text">Auto-backup on game exit</span>
                      <label className="version-switch">
                        <input
                          type="checkbox"
                          aria-label="Auto-backup on game exit"
                          checked={cloudAutoSyncOnExit}
                          onChange={(e) => persistCloudPatch({ cloud_auto_sync_on_exit: e.target.checked })}
                        />
                        <span></span>
                      </label>
                    </div>

                    <div
                      className="settings-toggle-row"
                      title="Maximum pre-restore local safety snapshots kept per game"
                    >
                      <span className="settings-toggle-text">Safety backup retention</span>
                      <select
                        aria-label="Safety backup retention"
                        className="settings-front-filter-select backup-provider-select"
                        value={String(safetyRetention)}
                        onChange={(e) => persistCloudPatch({ cloud_safety_retention: Number(e.target.value) })}
                      >
                        <option value="3">Keep last 3</option>
                        <option value="5">Keep last 5</option>
                        <option value="10">Keep last 10</option>
                      </select>
                    </div>
                  </div>
                </div>
              </div>

              <div className="backup-setup-card">
                <div className="backup-setup-card-header">
                  <h3 className="backup-setup-card-title">Cloud Provider</h3>
                </div>
                <div className="backup-provider-fields">
                  <div className="settings-toggle-row">
                    <span className="settings-toggle-text">Cloud provider</span>
                    <select
                      aria-label="Cloud provider"
                      className="settings-front-filter-select backup-provider-select"
                      value={selectedProvider}
                      onChange={(e) => {
                        userEditedProviderRef.current = true;
                        setSelectedProvider(e.target.value as Exclude<CloudProviderId, 'local'>);
                      }}
                    >
                      {PROVIDER_OPTIONS.map((opt) => (
                        <option key={opt.id} value={opt.id}>
                          {opt.label}
                        </option>
                      ))}
                    </select>
                  </div>

                  <div className="settings-toggle-row backup-remote-folder-row">
                    <span className="settings-toggle-text">Remote folder</span>
                    <input
                      type="text"
                      aria-label="Remote folder"
                      className="settings-input"
                      value={remotePath}
                      onChange={(e) => setRemotePath(e.target.value)}
                      onBlur={() => {
                        const trimmed = remotePath.trim() || 'AetherCloud';
                        if (trimmed !== (settings?.cloud_remote_path || 'AetherCloud')) {
                          persistCloudPatch({ cloud_remote_path: trimmed });
                        }
                      }}
                      placeholder="AetherCloud"
                    />
                  </div>

                  {selectedProvider === 'drive' && (
                    <>
                      <p className="backup-provider-hint">
                        Override Aether&apos;s built-in Google Drive OAuth client with your own Desktop OAuth
                        credentials.
                      </p>
                      <input
                        type="text"
                        aria-label="Google Drive Client ID"
                        className="settings-input"
                        value={driveClientId}
                        onChange={(e) => setDriveClientId(e.target.value)}
                        placeholder="Client ID (optional)"
                      />
                      <input
                        type="password"
                        aria-label="Google Drive Client Secret"
                        className="settings-input"
                        value={driveClientSecret}
                        onChange={(e) => setDriveClientSecret(e.target.value)}
                        placeholder="Client Secret (optional)"
                      />
                    </>
                  )}

                  {selectedProvider === 's3' && (
                    <>
                      <input
                        type="text"
                        aria-label="S3 Endpoint"
                        className="settings-input"
                        value={s3Endpoint}
                        onChange={(e) => setS3Endpoint(e.target.value)}
                        placeholder="Endpoint URL (e.g. https://<account>.r2.cloudflarestorage.com)"
                      />
                      <input
                        type="text"
                        aria-label="S3 Bucket"
                        className="settings-input"
                        value={s3Bucket}
                        onChange={(e) => setS3Bucket(e.target.value)}
                        placeholder="Bucket name"
                      />
                      <input
                        type="text"
                        aria-label="S3 Region"
                        className="settings-input"
                        value={s3Region}
                        onChange={(e) => setS3Region(e.target.value)}
                        placeholder="Region (e.g. auto)"
                      />
                      <input
                        type="text"
                        aria-label="S3 Access Key"
                        className="settings-input"
                        value={s3AccessKey}
                        onChange={(e) => setS3AccessKey(e.target.value)}
                        placeholder="Access Key ID"
                      />
                      <input
                        type="password"
                        aria-label="S3 Secret Key"
                        className="settings-input"
                        value={s3SecretKey}
                        onChange={(e) => setS3SecretKey(e.target.value)}
                        placeholder="Secret Access Key"
                      />
                    </>
                  )}

                  {selectedProvider === 'webdav' && (
                    <>
                      <input
                        type="text"
                        aria-label="WebDAV URL"
                        className="settings-input"
                        value={webdavUrl}
                        onChange={(e) => setWebdavUrl(e.target.value)}
                        placeholder="https://dav.example.com/remote.php/dav/files/user/"
                      />
                      <input
                        type="text"
                        aria-label="WebDAV Vendor"
                        className="settings-input"
                        value={webdavVendor}
                        onChange={(e) => setWebdavVendor(e.target.value)}
                        placeholder="Vendor (e.g. nextcloud, owncloud, other)"
                      />
                      <input
                        type="text"
                        aria-label="WebDAV Username"
                        className="settings-input"
                        value={webdavUser}
                        onChange={(e) => setWebdavUser(e.target.value)}
                        placeholder="Username"
                      />
                      <input
                        type="password"
                        aria-label="WebDAV Password"
                        className="settings-input"
                        value={webdavPass}
                        onChange={(e) => setWebdavPass(e.target.value)}
                        placeholder="Password"
                      />
                    </>
                  )}

                  <div className="backup-setup-actions">
                    {isSelectedProviderConnected && !authorizing ? (
                      <button
                        type="button"
                        className="settings-secondary-btn backup-setup-action-btn backup-disconnect-btn"
                        disabled={disconnecting || testing}
                        onClick={() => void handleDisconnectProvider()}
                      >
                        {disconnecting ? 'Disconnecting...' : 'Disconnect'}
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="save-settings-btn backup-setup-action-btn"
                        disabled={authorizing || disconnecting}
                        onClick={() => void handleConnectProvider()}
                      >
                        {authorizing ? (isOAuth ? 'Authorizing...' : 'Connecting...') : 'Connect'}
                      </button>
                    )}
                    {authorizing && isOAuth && (
                      <button
                        type="button"
                        className="settings-secondary-btn backup-setup-action-btn"
                        onClick={() => void handleCancelAuth()}
                      >
                        Cancel
                      </button>
                    )}
                    <button
                      type="button"
                      className="settings-secondary-btn backup-setup-action-btn"
                      disabled={testing || authorizing || disconnecting || !configuredProvider}
                      title={providerDisabledTitle}
                      onClick={() => void handleTestConnection()}
                    >
                      {testing ? 'Testing...' : 'Test'}
                    </button>
                  </div>
                </div>
              </div>

              <div className="backup-setup-card">
                <div className="backup-setup-card-header">
                  <h3 className="backup-setup-card-title">Backup Archive</h3>
                </div>
                <p className="backup-setup-card-subtitle">
                  Export all local backups to a single .zip archive or import one on another PC.
                </p>
                <div className="backup-local-actions">
                  <button
                    type="button"
                    className="settings-secondary-btn backup-setup-action-btn"
                    disabled={transferringArchive !== null || anySyncBusy}
                    onClick={() => void handleExportBackup()}
                  >
                    {transferringArchive === 'export' ? 'Exporting...' : 'Export Backup'}
                  </button>
                  <button
                    type="button"
                    className="settings-secondary-btn backup-setup-action-btn"
                    disabled={transferringArchive !== null || anySyncBusy}
                    onClick={() => void handleImportBackup()}
                  >
                    {transferringArchive === 'import' ? 'Importing...' : 'Import Backup'}
                  </button>
                  <button
                    type="button"
                    className="settings-secondary-btn backup-setup-action-btn"
                    onClick={() => void handleOpenBackupRoot()}
                  >
                    Open Folder
                  </button>
                </div>
              </div>
            </div>
          )}
        </div>
      )}

      {/* External Tool Install Gate Modal */}
      {toolInstallTarget && (
        <ExternalToolInstallModal
          key={toolInstallTarget.toolId}
          status={toolInstallTarget}
          onInstalled={() => void handleToolInstalled()}
          onCancel={() => setToolInstallTarget(null)}
        />
      )}

      {/* Custom Save Path Modal */}
      {pathsModalGame && (
        <ModalShell
          title={`Save Path: ${pathsModalGame.name}`}
          onClose={() => setPathsModalGame(null)}
          containerClassName="uninstall-modal"
          bodyClassName="uninstall-modal-body"
        >
          <p className="backup-modal-lead">
            Override automatic save detection with a custom folder. Leave empty to use automatic detection.
          </p>

          {pathsModalGame.saveSource !== 'custom' && pathsModalGame.resolvedPaths.length > 0 && (
            <div className="backup-paths-auto-note">
              <span>Auto-detected ({saveSourceMeta(pathsModalGame.saveSource).label}):</span>
              <ul>
                {pathsModalGame.resolvedPaths.map((p) => (
                  <li key={p}>{p}</li>
                ))}
              </ul>
            </div>
          )}

          <div className="settings-input-wrap backup-path-field">
            <input
              type="text"
              aria-label="Custom save path"
              className="settings-input"
              placeholder={pathsModalGame.resolvedPaths[0] ?? 'C:/Users/.../AppData/LocalLow/Studio/Game'}
              value={draftCustomPath}
              onChange={(e) => setDraftCustomPath(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  void handleSaveCustomPaths();
                }
              }}
            />
            <button
              type="button"
              className="settings-input-eye"
              title="Browse for save folder"
              aria-label="Browse for save folder"
              onClick={() => void handlePickCustomFolder()}
            >
              <FolderIcon size={16} />
            </button>
          </div>

          <div className="uninstall-modal-actions">
            <button
              type="button"
              className="uninstall-btn uninstall-btn-primary"
              disabled={savingPaths}
              onClick={() => void handleSaveCustomPaths()}
            >
              {savingPaths ? 'Saving...' : 'Save'}
            </button>
            <button
              type="button"
              className="uninstall-btn uninstall-btn-secondary"
              disabled={savingPaths}
              onClick={() => setPathsModalGame(null)}
            >
              Cancel
            </button>
          </div>
        </ModalShell>
      )}

      {/* Safety Backups Modal */}
      {safetyModalGame && (
        <ModalShell
          title={`Safety Backups: ${safetyModalGame.name}`}
          onClose={() => setSafetyModalGame(null)}
          containerClassName="uninstall-modal"
          bodyClassName="uninstall-modal-body"
        >
          <p className="backup-modal-lead">
            Local snapshots captured automatically before each cloud restore for {safetyModalGame.name}.
          </p>
          {loadingSafety ? (
            <div className="backup-empty-state">Loading safety backups...</div>
          ) : safetySnapshots.length === 0 ? (
            <div className="backup-empty-state">No local safety backups found for this game.</div>
          ) : (
            <ul className="backup-paths-list">
              {safetySnapshots.map((snap) => (
                <li key={snap.snapshotId} className="backup-paths-item">
                  <span>
                    {formatTimestamp(snap.createdAt)} · {formatKilobytes(snap.sizeBytes)}
                  </span>
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-ghost"
                    disabled={cloud.busy}
                    onClick={() => void handleRestoreSafetySnapshot(snap.snapshotId)}
                  >
                    Restore
                  </button>
                </li>
              ))}
            </ul>
          )}
          <div className="uninstall-modal-actions">
            <button
              type="button"
              className="uninstall-btn uninstall-btn-secondary"
              onClick={() => setSafetyModalGame(null)}
            >
              Close
            </button>
          </div>
        </ModalShell>
      )}

      {/* Exclude Game Modal */}
      {excludeModalGame && (
        <ModalShell
          title={`Exclude: ${excludeModalGame.name}`}
          onClose={() => {
            if (!updatingExcluded) setExcludeModalGame(null);
          }}
          closeDisabled={updatingExcluded}
          containerClassName="uninstall-modal"
          bodyClassName="uninstall-modal-body"
        >
          <p className="backup-modal-lead">
            {excludeModalGame.name} will be ignored by {cloudReady ? 'Sync All' : 'Backup All'} and automatic backups on
            game exit. You can include it again at any time.
          </p>
          {((excludeModalGame.localBackupBytes ?? 0) > 0 ||
            Boolean(cloud.remoteStatusByApp[excludeModalGame.appId]?.remoteSha256)) && (
            <label className="backup-exclude-delete-check">
              <span>
                Also delete existing save backup for this game{cloudReady ? ' (local and cloud)' : ' (local)'}
              </span>
              <input
                type="checkbox"
                checked={deleteExcludedBackup}
                disabled={updatingExcluded}
                onChange={(e) => setDeleteExcludedBackup(e.target.checked)}
              />
            </label>
          )}
          <div className="uninstall-modal-actions">
            <button
              type="button"
              className="uninstall-btn uninstall-btn-danger"
              disabled={updatingExcluded}
              onClick={() => void handleConfirmExclude()}
            >
              {updatingExcluded ? 'Excluding...' : 'Exclude'}
            </button>
            <button
              type="button"
              className="uninstall-btn uninstall-btn-secondary"
              disabled={updatingExcluded}
              onClick={() => setExcludeModalGame(null)}
            >
              Cancel
            </button>
          </div>
        </ModalShell>
      )}

      {/* Conflict Resolution Modal */}
      {cloud.conflict && (
        <CloudConflictModal
          gameName={conflictGameName}
          conflict={cloud.conflict}
          busy={cloud.busy}
          progress={cloud.progress}
          resolvingChoice={cloud.resolvingConflictChoice}
          onResolve={(resolution) => {
            void cloud.resolveConflict(resolution).then(() => refreshEverything());
          }}
          onClose={cloud.dismissConflict}
        />
      )}

      {/* Steam Close Confirmation Modal */}
      {cloud.pendingSteamClose && (
        <SteamCloseConfirmModal
          onConfirm={() => {
            void cloud.confirmSteamClose().then(() => refreshEverything());
          }}
          secondaryAction={
            cloud.pendingSteamClose.kind !== 'safety' && cloudIncludeSaves
              ? {
                  label: 'Restore saves only',
                  onClick: () => {
                    void cloud.confirmRestoreSavesOnly(activeScope).then(() => refreshEverything());
                  },
                }
              : null
          }
          onCancel={cloud.cancelSteamClose}
        />
      )}
    </div>
  );
});
