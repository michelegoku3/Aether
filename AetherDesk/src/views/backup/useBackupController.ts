import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getSettings, type AppSettings } from '../../hooks/useSettings';
import { useCloudSaves } from '../../hooks/useCloudSaves';
import { formatKilobytes } from '../../util/format';
import type { ExternalToolStatus } from '../../types/externalTools';
import {
  CLOUD_SYNC_BATCH_PROGRESS_EVENT,
  CLOUD_TRANSFER_PROGRESS_EVENT,
  type BackupGameEntry,
  type CloudProviderConfig,
  type CloudProviderId,
  type CloudStatusSnapshot,
  type CloudSyncBatchProgress,
  type CloudSyncScopeOverride,
  type CloudTransferProgress,
  type SafetyBackupInfo,
} from '../../types/cloud';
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
} from '../../util/cloudApi';
import { isCancelledError, toErrorMessage } from '../../util/errors';
import { toast } from '../../ui/toastStore';
import { BACKUP_HINT_DISMISSED_KEY, normalizeProviderId, type BackupTab, type GamesFilter } from './backupFormat';

export function useBackupController(onSettingsUpdated?: (settings: AppSettings) => void) {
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

  const cloud = useCloudSaves();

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

    const register = <T>(eventName: string, handler: (payload: T) => void) => {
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
          setSettings(saved);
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

  return {
    status,
    settings,
    activeTab,
    setActiveTab,
    userSelectedTabRef,
    toolInstallTarget,
    setToolInstallTarget,
    searchQuery,
    setSearchQuery,
    gamesFilter,
    setGamesFilter,
    bannerDismissed,
    openMenuAppId,
    setOpenMenuAppId,
    selectedProvider,
    setSelectedProvider,
    remotePath,
    setRemotePath,
    authorizing,
    testing,
    disconnecting,
    transferringArchive,
    cancellingSync,
    batchProgress,
    userEditedProviderRef,
    pathsModalGame,
    setPathsModalGame,
    draftCustomPath,
    setDraftCustomPath,
    savingPaths,
    safetyModalGame,
    setSafetyModalGame,
    safetySnapshots,
    loadingSafety,
    excludeModalGame,
    setExcludeModalGame,
    deleteExcludedBackup,
    setDeleteExcludedBackup,
    updatingExcluded,
    driveClientId,
    setDriveClientId,
    driveClientSecret,
    setDriveClientSecret,
    s3Endpoint,
    setS3Endpoint,
    s3Region,
    setS3Region,
    s3Bucket,
    setS3Bucket,
    s3AccessKey,
    setS3AccessKey,
    s3SecretKey,
    setS3SecretKey,
    webdavUrl,
    setWebdavUrl,
    webdavVendor,
    setWebdavVendor,
    webdavUser,
    setWebdavUser,
    webdavPass,
    setWebdavPass,
    loadingGames,
    cloud,
    configuredProvider,
    refreshGames,
    refreshEverything,
    persistCloudPatch,
    handleToolInstalled,
    handleConnectProvider,
    handleCancelAuth,
    handleTestConnection,
    handleDisconnectProvider,
    handleOpenBackupRoot,
    handleExportBackup,
    handleImportBackup,
    handleCancelSync,
    handleSyncAll,
    cloudIncludeSaves,
    cloudIncludeAchievements,
    cloudIncludePlaytime,
    cloudIncludeLuaManifests,
    activeScope,
    handleGameBackup,
    handleGameRestore,
    handleGameSmartSync,
    handleOpenSaveFolder,
    openPathsModal,
    handlePickCustomFolder,
    handleSaveCustomPaths,
    openSafetyModal,
    handleRestoreSafetySnapshot,
    openExcludeModal,
    handleConfirmExclude,
    handleIncludeGame,
    handleDismissBanner,
    isOAuth,
    isSelectedProviderConnected,
    toolsReady,
    cloudReady,
    cloudAutoSyncOnExit,
    safetyRetention,
    anySyncBusy,
    activeTransfer,
    allGames,
    needsInitialSync,
    providerDisabledTitle,
    conflictCount,
    totalLocalBackupBytes,
    filteredGames,
    conflictGameName,
  };
}
