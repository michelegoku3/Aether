import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getSettings, type AppSettings } from '../hooks/useSettings';
import { useCloudSaves } from '../hooks/useCloudSaves';
import { CloudConflictModal } from '../modals/CloudConflictModal';
import { ExternalToolInstallModal } from '../modals/ExternalToolInstallModal';
import { SteamCloseConfirmModal } from '../modals/SteamCloseConfirmModal';
import { ModalShell } from '../ui/ModalShell';
import { RefreshIcon } from '../ui/icons';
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
  cloudGetStatus,
  cloudListBackupGames,
  cloudOpenSaveFolder,
  cloudPickSaveFolder,
  cloudSetCustomSavePaths,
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

const PROVIDER_OPTIONS: Array<{ id: CloudProviderId; label: string }> = [
  { id: 'drive', label: 'Google Drive' },
  { id: 'oneDrive', label: 'OneDrive' },
  { id: 'dropbox', label: 'Dropbox' },
  { id: 's3', label: 'S3 / Cloudflare R2' },
  { id: 'webdav', label: 'WebDAV' },
  { id: 'local', label: 'Local folder' },
];

const GOOGLE_DRIVE_CLIENT_ID_DOC_URL = 'https://rclone.org/drive/#making-your-own-client-id';

function normalizeProviderId(raw: string): CloudProviderId {
  switch (raw.toLowerCase()) {
    case 'onedrive':
      return 'oneDrive';
    case 'dropbox':
      return 'dropbox';
    case 's3':
      return 's3';
    case 'webdav':
      return 'webdav';
    case 'local':
      return 'local';
    default:
      return 'drive';
  }
}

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

function cloudStatusPillMeta(status: CloudSyncStatus): { label: string; className: string } | null {
  switch (status) {
    case 'upToDate':
      return { label: 'Up to date', className: 'backup-status-pill backup-status-pill--upToDate' };
    case 'cloudNewer':
      return { label: 'Cloud newer ↓', className: 'backup-status-pill backup-status-pill--cloudNewer' };
    case 'localOnly':
      return { label: 'Local only ↑', className: 'backup-status-pill backup-status-pill--localOnly' };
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

function gateActionLabel(ludusavi: ExternalToolStatus, rclone: ExternalToolStatus): string {
  const ludusaviMissing = ludusavi.state !== 'ready';
  const rcloneMissing = rclone.state !== 'ready';
  if (ludusaviMissing && rcloneMissing) {
    return 'Install required tools';
  }
  const target = ludusaviMissing ? ludusavi : rclone;
  if (target.state === 'outdated') return `Update ${target.displayName}`;
  if (target.state === 'corrupted') return `Reinstall ${target.displayName}`;
  return `Install ${target.displayName}`;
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
  const [driveAdvancedExpanded, setDriveAdvancedExpanded] = useState(false);
  const [openMenuAppId, setOpenMenuAppId] = useState<number | null>(null);
  const autoCheckedCloudRef = useRef(false);

  const [selectedProvider, setSelectedProvider] = useState<CloudProviderId>('drive');
  const [remotePath, setRemotePath] = useState('AetherCloud');
  const [authorizing, setAuthorizing] = useState(false);
  const [testing, setTesting] = useState(false);
  const [syncingAll, setSyncingAll] = useState(false);
  const [cancellingSync, setCancellingSync] = useState(false);
  const [batchProgress, setBatchProgress] = useState<CloudSyncBatchProgress | null>(null);
  const [transferProgress, setTransferProgress] = useState<CloudTransferProgress | null>(null);
  const [savingSetting, setSavingSetting] = useState(false);
  const userEditedProviderRef = useRef(false);

  // Per-game modals: custom paths & safety snapshots
  const [pathsModalGame, setPathsModalGame] = useState<BackupGameEntry | null>(null);
  const [draftCustomPaths, setDraftCustomPaths] = useState<string[]>([]);
  const [manualPathInput, setManualPathInput] = useState('');
  const [savingPaths, setSavingPaths] = useState(false);

  const [safetyModalGame, setSafetyModalGame] = useState<BackupGameEntry | null>(null);
  const [safetySnapshots, setSafetySnapshots] = useState<SafetyBackupInfo[]>([]);
  const [loadingSafety, setLoadingSafety] = useState(false);

  // Google Drive optional custom OAuth client fields
  const [driveClientId, setDriveClientId] = useState('');
  const [driveClientSecret, setDriveClientSecret] = useState('');

  // S3 / R2 fields
  const [s3Endpoint, setS3Endpoint] = useState('');
  const [s3Region, setS3Region] = useState('auto');
  const [s3Bucket, setS3Bucket] = useState('');
  const [s3AccessKey, setS3AccessKey] = useState('');
  const [s3SecretKey, setS3SecretKey] = useState('');

  // WebDAV fields
  const [webdavUrl, setWebdavUrl] = useState('');
  const [webdavVendor, setWebdavVendor] = useState('other');
  const [webdavUser, setWebdavUser] = useState('');
  const [webdavPass, setWebdavPass] = useState('');

  // Local folder field
  const [localPath, setLocalPath] = useState('');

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
        void refreshAll();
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
  }, [refreshAll]);

  const persistCloudPatch = useCallback(
    async (patch: Partial<AppSettings>) => {
      setSavingSetting(true);
      try {
        const current = await getSettings();
        const next: AppSettings = { ...current, ...patch };
        const saved = await invoke<AppSettings>('save_settings', { settings: next, base: current });
        setSettings(saved);
        onSettingsUpdated?.(saved);
      } catch (err) {
        showToast(toErrorMessage(err), 'error');
      } finally {
        setSavingSetting(false);
      }
    },
    [onSettingsUpdated, showToast]
  );

  const handleToolInstalled = async () => {
    setToolInstallTarget(null);
    const snap = await refreshAll();
    if (!snap) return;
    if (snap.ludusavi.state !== 'ready') {
      setToolInstallTarget(snap.ludusavi);
    } else if (snap.rclone.state !== 'ready') {
      setToolInstallTarget(snap.rclone);
    }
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
      case 'local':
        return { provider: 'local', path: localPath.trim() };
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
      await refreshAll();
      if (results.length === 0) {
        showToast('No managed games found to sync.', 'info');
      } else {
        const failed = results.filter((r) => r.phase === 'failed').length;
        const conflicts = results.filter((r) => r.phase === 'conflict').length;
        const synced = results.length - failed - conflicts;
        if (failed > 0 || conflicts > 0) {
          showToast(`Synced ${synced}/${results.length} game(s) (${conflicts} conflict, ${failed} failed).`, 'error');
        } else {
          showToast(`Synced ${synced} game(s) to cloud.`, 'success');
        }
      }
    } catch (err) {
      if (isCancelledError(err)) {
        showToast('Cloud sync cancelled.', 'info');
        await refreshAll();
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
    await refreshAll();
  };

  const handleGameRestore = async (entry: BackupGameEntry) => {
    setCancellingSync(false);
    await cloud.restoreGame(entry.appId, { scopeOverride: activeScope });
    await refreshAll();
  };

  const handleGameSmartSync = async (entry: BackupGameEntry) => {
    setCancellingSync(false);
    await cloud.smartSyncGame(entry.appId, { scopeOverride: activeScope });
    await refreshAll();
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
    setDraftCustomPaths([...entry.customSavePaths]);
    setManualPathInput('');
  };

  const handlePickCustomFolder = async () => {
    try {
      const folder = await cloudPickSaveFolder();
      if (!folder) return;
      const trimmed = folder.trim();
      if (!trimmed) return;
      setDraftCustomPaths((prev) =>
        prev.some((p) => p.toLowerCase() === trimmed.toLowerCase()) ? prev : [...prev, trimmed]
      );
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    }
  };

  const handleAddManualPath = () => {
    const trimmed = manualPathInput.trim();
    if (!trimmed) return;
    setDraftCustomPaths((prev) =>
      prev.some((p) => p.toLowerCase() === trimmed.toLowerCase()) ? prev : [...prev, trimmed]
    );
    setManualPathInput('');
  };

  const handleSaveCustomPaths = async () => {
    if (!pathsModalGame) return;
    setSavingPaths(true);
    try {
      const saved = await cloudSetCustomSavePaths(pathsModalGame.appId, draftCustomPaths);
      setPathsModalGame(null);
      await refreshGames();
      showToast(
        saved.length > 0
          ? `Saved ${saved.length} custom save path(s) for ${pathsModalGame.name}.`
          : `Cleared custom save paths for ${pathsModalGame.name} (automatic detection active).`,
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
      await refreshAll();
    }
  };

  const isOAuth = selectedProvider === 'drive' || selectedProvider === 'oneDrive' || selectedProvider === 'dropbox';
  const toolsReady = status?.ludusavi.state === 'ready' && status?.rclone.state === 'ready';
  const cloudReady = Boolean(toolsReady && configuredProvider);
  const cloudAutoSyncOnExit = settings?.cloud_auto_sync_on_exit !== false;
  const anySyncBusy = syncingAll || cloud.busy;
  const activeTransfer = transferProgress ?? cloud.progress;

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

  const conflictCount = useMemo(() => games.filter((g) => g.pendingConflict !== null).length, [games]);

  const filteredGames = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return games.filter((g) => {
      if (gamesFilter === 'withSaves' && g.saveSource === 'none') return false;
      if (gamesFilter === 'noSaves' && g.saveSource !== 'none') return false;
      if (gamesFilter === 'conflicts' && !g.pendingConflict) return false;
      if (!q) return true;
      return g.name.toLowerCase().includes(q) || String(g.appId).includes(q);
    });
  }, [games, gamesFilter, searchQuery]);

  const conflictGameName = useMemo(() => {
    if (!cloud.conflict) return undefined;
    return games.find((g) => g.appId === cloud.conflict?.appId)?.name;
  }, [cloud.conflict, games]);

  const nextMissingTool = status
    ? status.ludusavi.state !== 'ready'
      ? status.ludusavi
      : status.rclone.state !== 'ready'
        ? status.rclone
        : null
    : null;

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
      ) : !toolsReady && nextMissingTool ? (
        <div className="backup-gate-wrap">
          <div className="backup-gate-card">
            <h2 className="backup-gate-title">Backup tools required</h2>
            <p className="backup-gate-copy">
              Backup requires <strong>Ludusavi</strong> to detect and archive game saves and <strong>rclone</strong> to
              sync them with your cloud storage.
            </p>
            <div className="backup-gate-tools">
              <div className="backup-gate-tool-row">
                <span className="backup-gate-tool-name">{status.ludusavi.displayName}</span>
                <span
                  className={`backup-gate-tool-state${
                    status.ludusavi.state === 'ready' ? ' backup-gate-tool-state--ready' : ''
                  }`}
                >
                  {describeToolState(status.ludusavi)}
                </span>
              </div>
              <div className="backup-gate-tool-row">
                <span className="backup-gate-tool-name">{status.rclone.displayName}</span>
                <span
                  className={`backup-gate-tool-state${
                    status.rclone.state === 'ready' ? ' backup-gate-tool-state--ready' : ''
                  }`}
                >
                  {describeToolState(status.rclone)}
                </span>
              </div>
            </div>
            <button type="button" className="save-settings-btn" onClick={() => setToolInstallTarget(nextMissingTool)}>
              {gateActionLabel(status.ludusavi, status.rclone)}
            </button>
          </div>
        </div>
      ) : (
        <div className="settings-form backup-content">
          <div className="version-tabs backup-tabs" role="tablist" aria-label="Backup sections">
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
                    {activeTransfer && activeTransfer.totalBytes > 0 && (
                      <span>
                        {formatMegabytes(activeTransfer.transferredBytes)} /{' '}
                        {formatMegabytes(activeTransfer.totalBytes)}
                        {activeTransfer.speedBps > 0 ? ` · ${formatSpeed(activeTransfer.speedBps)}` : ''}
                      </span>
                    )}
                  </div>
                  {activeTransfer?.currentFile && (
                    <div className="backup-progress-file" title={activeTransfer.currentFile}>
                      {activeTransfer.currentFile}
                    </div>
                  )}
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
                  placeholder="Search games or AppID..."
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                />
                <div className="backup-filter-group" role="group" aria-label="Filter backup games">
                  {(
                    [
                      { id: 'all', label: 'All' },
                      { id: 'withSaves', label: 'With saves' },
                      { id: 'noSaves', label: 'No saves' },
                      { id: 'conflicts', label: conflictCount > 0 ? `Conflicts (${conflictCount})` : 'Conflicts' },
                    ] as const
                  ).map((tab) => (
                    <button
                      key={tab.id}
                      type="button"
                      aria-pressed={gamesFilter === tab.id}
                      className={`dlc-toolbar-btn backup-toolbar-btn${
                        gamesFilter === tab.id ? ' dlc-toolbar-btn--active' : ''
                      }`}
                      onClick={() => setGamesFilter(tab.id)}
                    >
                      {tab.label}
                    </button>
                  ))}
                </div>
                <button
                  type="button"
                  className="dlc-toolbar-btn backup-toolbar-btn"
                  disabled={cloud.checkingCloud || anySyncBusy || !cloudReady}
                  title={providerDisabledTitle}
                  onClick={() => void cloud.refreshRemoteStatus()}
                >
                  {cloud.checkingCloud ? 'Checking...' : 'Check cloud'}
                </button>
                {anySyncBusy ? (
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-danger backup-toolbar-primary"
                    disabled={cancellingSync}
                    onClick={() => void handleCancelSync()}
                  >
                    {cancellingSync ? 'Cancelling...' : 'Cancel'}
                  </button>
                ) : (
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-primary backup-toolbar-primary"
                    disabled={anySyncBusy || authorizing || !cloudReady}
                    title={providerDisabledTitle}
                    onClick={() => void handleSyncAll()}
                  >
                    Sync all
                  </button>
                )}
                <button
                  type="button"
                  className="dlc-toolbar-icon-btn"
                  title="Refresh"
                  aria-label="Refresh"
                  disabled={loadingGames}
                  onClick={() => void refreshGames()}
                >
                  <RefreshIcon size={15} />
                </button>
              </div>

              <h4 className="ach-section-header dlc-section-header">MANAGED GAMES ({filteredGames.length})</h4>

              {filteredGames.length === 0 ? (
                <div className="dlc-modal-center dlc-list-empty">
                  <p className="dlc-modal-muted">
                    {games.length === 0
                      ? 'No managed games found in Steam yet.'
                      : 'No games match the current search or filter.'}
                  </p>
                </div>
              ) : (
                <div className="dlc-list backup-games-list">
                  {filteredGames.map((entry) => {
                    const badge = saveSourceMeta(entry.saveSource);
                    const remoteStatus = cloud.remoteStatusByApp[entry.appId];
                    const effectiveStatus: CloudSyncStatus = entry.pendingConflict
                      ? 'conflict'
                      : (remoteStatus?.status ?? 'unknown');
                    const statusPill = cloudStatusPillMeta(effectiveStatus);
                    const remoteSubtitle = remoteStatus ? formatRemoteMetaSubtitle(remoteStatus) : null;
                    const isRowBusy = cloud.activeAppId === entry.appId;
                    const isMenuOpen = openMenuAppId === entry.appId;
                    const pathsTooltip = entry.resolvedPaths.length > 0 ? entry.resolvedPaths.join('\n') : undefined;

                    const primaryLabel = isRowBusy
                      ? 'Working...'
                      : effectiveStatus === 'cloudNewer'
                        ? 'Restore ↓'
                        : effectiveStatus === 'localOnly'
                          ? 'Backup ↑'
                          : 'Sync';

                    return (
                      <div className="dlc-row backup-game-row" key={entry.appId}>
                        <div className="dlc-row-info">
                          <div className="dlc-row-title">{entry.name}</div>
                          <div className="dlc-row-sub">
                            <span>App ID {entry.appId}</span>
                            <span>·</span>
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
                                  : 'Never synced'}
                              </span>
                            )}
                          </div>
                        </div>

                        <div className="dlc-row-badges backup-row-badges">
                          <span className={badge.className} title={pathsTooltip}>
                            {badge.label}
                          </span>
                          {statusPill && <span className={statusPill.className}>{statusPill.label}</span>}
                        </div>

                        <div className="backup-game-actions">
                          {entry.pendingConflict ? (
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
                              disabled={anySyncBusy || !cloudReady}
                              title={providerDisabledTitle}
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
                                  Open save folder
                                </button>
                                <button
                                  type="button"
                                  role="menuitem"
                                  className="backup-overflow-item"
                                  disabled={anySyncBusy || !cloudReady}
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
                                  disabled={anySyncBusy || !cloudReady}
                                  onClick={() => {
                                    setOpenMenuAppId(null);
                                    void handleGameRestore(entry);
                                  }}
                                >
                                  Force Restore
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
                                  Save Paths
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
              <div className="settings-group">
                <label className="settings-label">Cloud Provider</label>
                <div className="settings-sub-options">
                  <div className="settings-toggle-row">
                    <span className="settings-toggle-text">Cloud provider</span>
                    <select
                      aria-label="Cloud provider"
                      className="settings-front-filter-select"
                      value={selectedProvider}
                      onChange={(e) => {
                        userEditedProviderRef.current = true;
                        setSelectedProvider(e.target.value as CloudProviderId);
                      }}
                    >
                      {PROVIDER_OPTIONS.map((opt) => (
                        <option key={opt.id} value={opt.id}>
                          {opt.label}
                        </option>
                      ))}
                    </select>
                  </div>

                  <div className="settings-toggle-row">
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
                          void persistCloudPatch({ cloud_remote_path: trimmed });
                        }
                      }}
                      placeholder="AetherCloud"
                    />
                  </div>

                  {selectedProvider === 'drive' && (
                    <div className="backup-advanced-oauth">
                      <button
                        type="button"
                        className="backup-advanced-toggle"
                        aria-expanded={driveAdvancedExpanded}
                        onClick={() => setDriveAdvancedExpanded((prev) => !prev)}
                      >
                        {driveAdvancedExpanded ? '▾' : '▸'} Advanced: Custom OAuth Client ID / Secret
                      </button>
                      {driveAdvancedExpanded && (
                        <div className="backup-advanced-oauth-fields">
                          <p className="backup-advanced-oauth-hint">
                            Optional: override Aether&apos;s built-in Google Drive OAuth client with your own Desktop
                            OAuth credentials —{' '}
                            <a href={GOOGLE_DRIVE_CLIENT_ID_DOC_URL} target="_blank" rel="noreferrer">
                              how to create a Google Drive Client ID
                            </a>
                            .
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
                        </div>
                      )}
                    </div>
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
                        placeholder="Region (auto)"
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
                        placeholder="Vendor (nextcloud, owncloud, other)"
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

                  {selectedProvider === 'local' && (
                    <input
                      type="text"
                      aria-label="Local sync folder"
                      className="settings-input"
                      value={localPath}
                      onChange={(e) => setLocalPath(e.target.value)}
                      placeholder="D:\\Backups\\AetherCloud"
                    />
                  )}

                  <div className="backup-setup-actions">
                    <button
                      type="button"
                      className="save-settings-btn"
                      disabled={authorizing}
                      onClick={() => void handleConnectProvider()}
                    >
                      {authorizing
                        ? isOAuth
                          ? 'Authorizing...'
                          : 'Connecting...'
                        : selectedProvider === 'drive'
                          ? 'Connect Google Drive'
                          : 'Connect'}
                    </button>
                    {authorizing && isOAuth && (
                      <button type="button" className="settings-secondary-btn" onClick={() => void handleCancelAuth()}>
                        Cancel
                      </button>
                    )}
                    <button
                      type="button"
                      className="settings-secondary-btn"
                      disabled={testing || authorizing || !configuredProvider}
                      title={providerDisabledTitle}
                      onClick={() => void handleTestConnection()}
                    >
                      {testing ? 'Testing...' : 'Test connection'}
                    </button>
                  </div>
                </div>
              </div>

              <div className="settings-separator"></div>

              <div className="settings-group">
                <label className="settings-label">What to Sync</label>
                <div className="backup-scope-bar">
                  <label className="backup-scope-chip">
                    <input
                      type="checkbox"
                      checked={cloudIncludeSaves}
                      disabled={savingSetting}
                      onChange={(e) => void persistCloudPatch({ cloud_include_saves: e.target.checked })}
                    />
                    <span>Game Saves</span>
                  </label>
                  <label className="backup-scope-chip">
                    <input
                      type="checkbox"
                      checked={cloudIncludeAchievements}
                      disabled={savingSetting}
                      onChange={(e) => void persistCloudPatch({ cloud_include_achievements: e.target.checked })}
                    />
                    <span>Achievements</span>
                  </label>
                  <label className="backup-scope-chip">
                    <input
                      type="checkbox"
                      checked={cloudIncludePlaytime}
                      disabled={savingSetting}
                      onChange={(e) => void persistCloudPatch({ cloud_include_playtime: e.target.checked })}
                    />
                    <span>Playtime</span>
                  </label>
                  <label className="backup-scope-chip">
                    <input
                      type="checkbox"
                      checked={cloudIncludeLuaManifests}
                      disabled={savingSetting}
                      onChange={(e) => void persistCloudPatch({ cloud_include_lua_manifests: e.target.checked })}
                    />
                    <span>Lua &amp; Manifests</span>
                  </label>
                </div>
              </div>

              <div className="settings-separator"></div>

              <div className="settings-group">
                <div className="settings-toggle-row" title="Automatically back up saves when a managed game exits">
                  <span className="settings-toggle-text">Auto-backup on game exit</span>
                  <label className="version-switch">
                    <input
                      type="checkbox"
                      aria-label="Auto-backup on game exit"
                      checked={cloudAutoSyncOnExit}
                      disabled={savingSetting}
                      onChange={(e) => void persistCloudPatch({ cloud_auto_sync_on_exit: e.target.checked })}
                    />
                    <span></span>
                  </label>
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

      {/* Custom Save Paths Modal */}
      {pathsModalGame && (
        <ModalShell
          title={`Save Paths — ${pathsModalGame.name}`}
          onClose={() => setPathsModalGame(null)}
          containerClassName="uninstall-modal"
          bodyClassName="uninstall-modal-body"
        >
          <p className="uninstall-modal-lead">
            Add one or more folders to override automatic save detection for App {pathsModalGame.appId}. Leave empty to
            use Steam Cloud / PCGamingWiki automatic discovery.
          </p>

          {pathsModalGame.saveSource !== 'custom' && pathsModalGame.resolvedPaths.length > 0 && (
            <div className="backup-paths-auto-note">
              <strong>Auto-detected ({saveSourceMeta(pathsModalGame.saveSource).label}):</strong>
              <ul>
                {pathsModalGame.resolvedPaths.map((p) => (
                  <li key={p}>{p}</li>
                ))}
              </ul>
            </div>
          )}

          <div className="backup-paths-controls">
            <button type="button" className="dlc-btn dlc-btn-ghost" onClick={() => void handlePickCustomFolder()}>
              Pick folder
            </button>
            <input
              type="text"
              aria-label="Custom save path"
              className="settings-input"
              placeholder="C:/Users/.../AppData/LocalLow/Studio/Game"
              value={manualPathInput}
              onChange={(e) => setManualPathInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  handleAddManualPath();
                }
              }}
            />
            <button type="button" className="dlc-btn dlc-btn-ghost" onClick={handleAddManualPath}>
              Add
            </button>
          </div>

          {draftCustomPaths.length === 0 ? (
            <div className="backup-empty-state">No custom paths configured (automatic detection active).</div>
          ) : (
            <ul className="backup-paths-list">
              {draftCustomPaths.map((pathItem) => (
                <li key={pathItem} className="backup-paths-item">
                  <span title={pathItem}>{pathItem}</span>
                  <button
                    type="button"
                    className="dlc-btn dlc-btn-ghost"
                    onClick={() => setDraftCustomPaths((prev) => prev.filter((p) => p !== pathItem))}
                  >
                    Remove
                  </button>
                </li>
              ))}
            </ul>
          )}

          <div className="uninstall-modal-actions">
            {draftCustomPaths.length > 0 && (
              <button
                type="button"
                className="uninstall-btn uninstall-btn-secondary"
                disabled={savingPaths}
                onClick={() => setDraftCustomPaths([])}
              >
                Clear all
              </button>
            )}
            <button
              type="button"
              className="uninstall-btn uninstall-btn-secondary"
              disabled={savingPaths}
              onClick={() => setPathsModalGame(null)}
            >
              Cancel
            </button>
            <button
              type="button"
              className="uninstall-btn uninstall-btn-primary"
              disabled={savingPaths}
              onClick={() => void handleSaveCustomPaths()}
            >
              {savingPaths ? 'Saving...' : 'Save paths'}
            </button>
          </div>
        </ModalShell>
      )}

      {/* Safety Backups Modal */}
      {safetyModalGame && (
        <ModalShell
          title={`Safety Backups — ${safetyModalGame.name}`}
          onClose={() => setSafetyModalGame(null)}
          containerClassName="uninstall-modal"
          bodyClassName="uninstall-modal-body"
        >
          <p className="uninstall-modal-lead">
            Local snapshots captured automatically before each cloud restore for App {safetyModalGame.appId}.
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

      {/* Conflict Resolution Modal */}
      {cloud.conflict && (
        <CloudConflictModal
          gameName={conflictGameName}
          conflict={cloud.conflict}
          busy={cloud.busy}
          progress={cloud.progress}
          resolvingChoice={cloud.resolvingConflictChoice}
          onResolve={(resolution) => {
            void cloud.resolveConflict(resolution).then(() => refreshAll());
          }}
          onClose={cloud.dismissConflict}
        />
      )}

      {/* Steam Close Confirmation Modal */}
      {cloud.pendingSteamClose && (
        <SteamCloseConfirmModal
          onConfirm={() => {
            void cloud.confirmSteamClose().then(() => refreshAll());
          }}
          secondaryAction={
            cloud.pendingSteamClose.kind !== 'safety' && cloudIncludeSaves
              ? {
                  label: 'Restore saves only',
                  onClick: () => {
                    void cloud.confirmRestoreSavesOnly(activeScope).then(() => refreshAll());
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
