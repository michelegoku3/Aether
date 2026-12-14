import { memo, useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getSettings, type AppSettings } from '../hooks/useSettings';
import {
  EXTERNAL_TOOL_PROGRESS_EVENT,
  type ExternalToolId,
  type ExternalToolInstallProgress,
  type ExternalToolStatus,
} from '../types/externalTools';
import {
  CLOUD_SYNC_BATCH_PROGRESS_EVENT,
  CLOUD_TRANSFER_PROGRESS_EVENT,
  type CloudProviderConfig,
  type CloudProviderId,
  type CloudStatusSnapshot,
  type CloudSyncBatchProgress,
  type CloudTransferProgress,
} from '../types/cloud';
import {
  cloudCancelAuth,
  cloudCancelSync,
  cloudConfigureProvider,
  cloudGetStatus,
  cloudSyncAll,
  cloudTestConnection,
} from '../util/cloudApi';
import { isCancelledError, toErrorMessage } from '../util/errors';
import { toast } from '../ui/toastStore';

export interface BackupViewProps {
  onSettingsUpdated?: (settings: AppSettings) => void;
}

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

function providerDisplayLabel(raw: string): string {
  if (!raw.trim()) return 'Not configured';
  const normalized = normalizeProviderId(raw);
  return PROVIDER_OPTIONS.find((opt) => opt.id === normalized)?.label ?? raw;
}

function formatMegabytes(bytes: number): string {
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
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

export const BackupView = memo(function BackupView({ onSettingsUpdated }: BackupViewProps) {
  const [status, setStatus] = useState<CloudStatusSnapshot | null>(null);
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [selectedProvider, setSelectedProvider] = useState<CloudProviderId>('drive');
  const [remotePath, setRemotePath] = useState('AetherCloud');
  const [installingTool, setInstallingTool] = useState<ExternalToolId | null>(null);
  const [installProgress, setInstallProgress] = useState<ExternalToolInstallProgress | null>(null);
  const [authorizing, setAuthorizing] = useState(false);
  const [testing, setTesting] = useState(false);
  const [syncingAll, setSyncingAll] = useState(false);
  const [cancellingSync, setCancellingSync] = useState(false);
  const [batchProgress, setBatchProgress] = useState<CloudSyncBatchProgress | null>(null);
  const [transferProgress, setTransferProgress] = useState<CloudTransferProgress | null>(null);
  const [savingSetting, setSavingSetting] = useState(false);
  const userEditedProviderRef = useRef(false);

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

  const refreshAll = useCallback(async () => {
    const [statusResult, settingsResult] = await Promise.allSettled([cloudGetStatus(), getSettings()]);
    if (statusResult.status === 'fulfilled') {
      const snap = statusResult.value;
      setStatus(snap);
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

    register<ExternalToolInstallProgress>(EXTERNAL_TOOL_PROGRESS_EVENT, (payload) => {
      if (payload.toolId === 'ludusavi' || payload.toolId === 'rclone') {
        setInstallProgress(payload);
      }
    });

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

  const handleInstallTool = async (toolId: ExternalToolId) => {
    setInstallingTool(toolId);
    setInstallProgress(null);
    try {
      await invoke<ExternalToolStatus>('install_external_tool', { toolId });
      await refreshAll();
      showToast(`${toolId === 'ludusavi' ? 'Ludusavi' : 'rclone'} installed.`, 'success');
    } catch (err) {
      showToast(toErrorMessage(err), 'error');
    } finally {
      setInstallingTool(null);
      setInstallProgress(null);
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

  const renderToolRow = (tool: ExternalToolStatus | undefined, toolId: ExternalToolId, label: string) => {
    const state = tool?.state ?? 'missing';
    const isInstalling = installingTool === toolId;
    const pct =
      isInstalling && installProgress?.totalBytes
        ? Math.min(100, Math.round((installProgress.downloadedBytes / installProgress.totalBytes) * 100))
        : null;

    return (
      <div className="settings-toggle-row" key={toolId}>
        <span className="settings-toggle-text">
          {label}{' '}
          <small style={{ opacity: 0.75 }}>({state === 'ready' ? (tool?.installedVersion ?? 'ready') : state})</small>
        </span>
        {state !== 'ready' ? (
          <button
            type="button"
            className="action-btn"
            disabled={installingTool !== null}
            onClick={() => void handleInstallTool(toolId)}
          >
            {isInstalling
              ? pct !== null
                ? `Installing ${pct}%`
                : 'Installing...'
              : state === 'corrupted'
                ? `Repair ${label}`
                : `Install ${label}`}
          </button>
        ) : (
          <span className="settings-tool-ready">Ready</span>
        )}
      </div>
    );
  };

  const isOAuth = selectedProvider === 'drive' || selectedProvider === 'oneDrive' || selectedProvider === 'dropbox';
  const toolsReady = status?.ludusavi.state === 'ready' && status?.rclone.state === 'ready';
  const cloudSavesEnabled = Boolean(settings?.cloud_saves_enabled ?? status?.enabled ?? false);
  const cloudAutoSyncOnExit = settings?.cloud_auto_sync_on_exit !== false;
  const cloudIncludeSaves = settings?.cloud_include_saves !== false;
  const cloudIncludeAchievements = settings?.cloud_include_achievements !== false;
  const cloudIncludePlaytime = settings?.cloud_include_playtime !== false;
  const cloudIncludeLuaManifests = settings?.cloud_include_lua_manifests !== false;

  const testDisabledTitle = !toolsReady
    ? 'Install Ludusavi and rclone first'
    : !configuredProvider
      ? 'Connect a cloud provider first'
      : undefined;

  const syncedAppsCount = status?.apps.filter((a) => a.lastSyncedAt !== null).length ?? 0;

  return (
    <div className="settings-view">
      <div className="settings-header">
        <h1 className="settings-title">Backup</h1>
        <p className="settings-subtitle">
          Back up and sync game saves, achievements, playtime, and Aether manifests to your cloud storage.
        </p>
      </div>
      <div className="settings-separator"></div>

      <div className="settings-form">
        <div className="settings-group">
          <label className="settings-label">Cloud Status</label>
          <div className="settings-toggle-row">
            <span className="settings-toggle-text">
              Provider: <strong>{providerDisplayLabel(configuredProvider)}</strong>
              {configuredProvider ? ` (${remotePath || 'AetherCloud'})` : ''}
              {syncedAppsCount > 0 ? ` — ${syncedAppsCount} synced game(s)` : ''}
            </span>
            <div style={{ display: 'flex', gap: '8px', alignItems: 'center' }}>
              <button
                type="button"
                className="action-btn"
                disabled={syncingAll || authorizing || !configuredProvider || !toolsReady}
                title={testDisabledTitle}
                onClick={() => void handleSyncAll()}
              >
                {syncingAll ? 'Syncing...' : 'Sync all'}
              </button>
              {syncingAll && (
                <button
                  type="button"
                  className="action-btn"
                  disabled={cancellingSync}
                  onClick={() => void handleCancelSync()}
                >
                  {cancellingSync ? 'Cancelling...' : 'Cancel'}
                </button>
              )}
            </div>
          </div>

          {syncingAll && (
            <div style={{ margin: '6px 0 10px' }}>
              <div
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  gap: '12px',
                  fontSize: '12px',
                  color: 'var(--color-muted)',
                  marginBottom: '6px',
                }}
              >
                <span>
                  {batchProgress
                    ? `Syncing ${batchProgress.completed}/${batchProgress.total}` +
                      (batchProgress.currentAppId ? ` — App ${batchProgress.currentAppId}` : '') +
                      ` · ${batchProgress.currentStage}`
                    : 'Syncing to cloud...'}
                </span>
                {transferProgress && transferProgress.totalBytes > 0 && (
                  <span>
                    {formatMegabytes(transferProgress.transferredBytes)} /{' '}
                    {formatMegabytes(transferProgress.totalBytes)}
                    {transferProgress.speedBps > 0 ? ` · ${formatSpeed(transferProgress.speedBps)}` : ''}
                  </span>
                )}
              </div>
              {transferProgress?.currentFile && (
                <div
                  style={{
                    fontSize: '11.5px',
                    opacity: 0.75,
                    marginBottom: '6px',
                    overflow: 'hidden',
                    textOverflow: 'ellipsis',
                    whiteSpace: 'nowrap',
                  }}
                  title={transferProgress.currentFile}
                >
                  {transferProgress.currentFile}
                </div>
              )}
              <div className="tool-install-progress-track">
                <div
                  className="tool-install-progress-bar"
                  style={{
                    width: `${
                      transferProgress && transferProgress.totalBytes > 0
                        ? Math.min(
                            100,
                            Math.round((transferProgress.transferredBytes / transferProgress.totalBytes) * 100)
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

          <div className="settings-toggle-row" title="Enable Cloud Saves sync controls and automatic exit backup">
            <span className="settings-toggle-text">Enable Cloud Saves</span>
            <label className="version-switch">
              <input
                type="checkbox"
                checked={cloudSavesEnabled}
                disabled={savingSetting}
                onChange={(e) => void persistCloudPatch({ cloud_saves_enabled: e.target.checked })}
              />
              <span></span>
            </label>
          </div>
        </div>
        <div className="settings-separator"></div>

        <div className="settings-group">
          <label className="settings-label">External Tools</label>
          <div className="settings-sub-options">
            {renderToolRow(status?.ludusavi, 'ludusavi', 'Ludusavi')}
            {renderToolRow(status?.rclone, 'rclone', 'rclone')}
          </div>
        </div>
        <div className="settings-separator"></div>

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
              <>
                <p style={{ fontSize: '0.85rem', opacity: 0.8, margin: '4px 0' }}>
                  Optional: rclone&apos;s shared Google OAuth client is rate-limited. Provide your own OAuth credentials
                  for reliable access —{' '}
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

            <div className="settings-toggle-row">
              <button
                type="button"
                className="action-btn"
                disabled={authorizing || !toolsReady}
                title={!toolsReady ? 'Install Ludusavi and rclone first' : undefined}
                onClick={() => void handleConnectProvider()}
              >
                {authorizing ? (isOAuth ? 'Authorizing...' : 'Connecting...') : 'Connect'}
              </button>
              {authorizing && isOAuth && (
                <button type="button" className="action-btn" onClick={() => void handleCancelAuth()}>
                  Cancel
                </button>
              )}
              <button
                type="button"
                className="action-btn"
                disabled={testing || authorizing || !configuredProvider || !toolsReady}
                title={testDisabledTitle}
                onClick={() => void handleTestConnection()}
              >
                {testing ? 'Testing...' : 'Test connection'}
              </button>
            </div>
          </div>
        </div>
        <div className="settings-separator"></div>

        <div className="settings-group">
          <label className="settings-label">Sync Preferences</label>
          <div className="settings-toggle-row" title="Automatically back up saves when a managed game exits">
            <span className="settings-toggle-text">Auto-backup on game exit</span>
            <label className="version-switch">
              <input
                type="checkbox"
                checked={cloudAutoSyncOnExit}
                disabled={savingSetting}
                onChange={(e) => void persistCloudPatch({ cloud_auto_sync_on_exit: e.target.checked })}
              />
              <span></span>
            </label>
          </div>

          <div className="settings-sub-options">
            <div className="settings-toggle-row">
              <span className="settings-toggle-text">Include game saves (Ludusavi)</span>
              <label className="version-switch">
                <input
                  type="checkbox"
                  checked={cloudIncludeSaves}
                  disabled={savingSetting}
                  onChange={(e) => void persistCloudPatch({ cloud_include_saves: e.target.checked })}
                />
                <span></span>
              </label>
            </div>

            <div className="settings-toggle-row">
              <span className="settings-toggle-text">Include achievements</span>
              <label className="version-switch">
                <input
                  type="checkbox"
                  checked={cloudIncludeAchievements}
                  disabled={savingSetting}
                  onChange={(e) => void persistCloudPatch({ cloud_include_achievements: e.target.checked })}
                />
                <span></span>
              </label>
            </div>

            <div className="settings-toggle-row">
              <span className="settings-toggle-text">Include playtime</span>
              <label className="version-switch">
                <input
                  type="checkbox"
                  checked={cloudIncludePlaytime}
                  disabled={savingSetting}
                  onChange={(e) => void persistCloudPatch({ cloud_include_playtime: e.target.checked })}
                />
                <span></span>
              </label>
            </div>

            <div className="settings-toggle-row">
              <span className="settings-toggle-text">Include .lua and .manifest files</span>
              <label className="version-switch">
                <input
                  type="checkbox"
                  checked={cloudIncludeLuaManifests}
                  disabled={savingSetting}
                  onChange={(e) => void persistCloudPatch({ cloud_include_lua_manifests: e.target.checked })}
                />
                <span></span>
              </label>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
});
