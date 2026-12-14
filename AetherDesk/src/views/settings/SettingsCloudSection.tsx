import React, { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import {
  EXTERNAL_TOOL_PROGRESS_EVENT,
  type ExternalToolId,
  type ExternalToolInstallProgress,
  type ExternalToolStatus,
} from '../../types/externalTools';
import type { CloudProviderConfig, CloudProviderId, CloudStatusSnapshot } from '../../types/cloud';
import { cloudCancelAuth, cloudConfigureProvider, cloudGetStatus, cloudTestConnection } from '../../util/cloudApi';
import { toErrorMessage } from '../../util/errors';

export interface SettingsCloudSectionProps {
  cloudSavesEnabled: boolean;
  setCloudSavesEnabled: (v: boolean) => void;
  cloudProvider: string;
  setCloudProvider: (v: string) => void;
  cloudRemoteName: string;
  cloudRemotePath: string;
  setCloudRemotePath: (v: string) => void;
  cloudAutoSyncOnExit: boolean;
  setCloudAutoSyncOnExit: (v: boolean) => void;
  cloudIncludeSaves: boolean;
  setCloudIncludeSaves: (v: boolean) => void;
  cloudIncludeAchievements: boolean;
  setCloudIncludeAchievements: (v: boolean) => void;
  cloudIncludePlaytime: boolean;
  setCloudIncludePlaytime: (v: boolean) => void;
  cloudIncludeLuaManifests: boolean;
  setCloudIncludeLuaManifests: (v: boolean) => void;
  showStatus: (message: string, type: 'success' | 'error') => void;
}

const PROVIDER_OPTIONS: Array<{ id: CloudProviderId; label: string }> = [
  { id: 'drive', label: 'Google Drive' },
  { id: 'oneDrive', label: 'OneDrive' },
  { id: 'dropbox', label: 'Dropbox' },
  { id: 's3', label: 'S3 / Cloudflare R2' },
  { id: 'webdav', label: 'WebDAV' },
  { id: 'local', label: 'Local folder' },
];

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

export const SettingsCloudSection: React.FC<SettingsCloudSectionProps> = ({
  cloudSavesEnabled,
  setCloudSavesEnabled,
  cloudProvider,
  setCloudProvider,
  cloudRemoteName,
  cloudRemotePath,
  setCloudRemotePath,
  cloudAutoSyncOnExit,
  setCloudAutoSyncOnExit,
  cloudIncludeSaves,
  setCloudIncludeSaves,
  cloudIncludeAchievements,
  setCloudIncludeAchievements,
  cloudIncludePlaytime,
  setCloudIncludePlaytime,
  cloudIncludeLuaManifests,
  setCloudIncludeLuaManifests,
  showStatus,
}) => {
  const [status, setStatus] = useState<CloudStatusSnapshot | null>(null);
  const [selectedProvider, setSelectedProvider] = useState<CloudProviderId>(() => normalizeProviderId(cloudProvider));
  const [installingTool, setInstallingTool] = useState<ExternalToolId | null>(null);
  const [installProgress, setInstallProgress] = useState<ExternalToolInstallProgress | null>(null);
  const [authorizing, setAuthorizing] = useState(false);
  const [testing, setTesting] = useState(false);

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

  const refreshStatus = useCallback(async () => {
    try {
      const snap = await cloudGetStatus();
      setStatus(snap);
    } catch {
      // Initial load may fail in non-Tauri unit environments.
    }
  }, []);

  useEffect(() => {
    void refreshStatus();
  }, [refreshStatus]);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;
    void listen<ExternalToolInstallProgress>(EXTERNAL_TOOL_PROGRESS_EVENT, (event) => {
      if (!active) return;
      if (event.payload.toolId === 'ludusavi' || event.payload.toolId === 'rclone') {
        setInstallProgress(event.payload);
      }
    })
      .then((fn) => {
        if (active) unlisten = fn;
        else fn();
      })
      .catch(() => {});

    return () => {
      active = false;
      if (unlisten) unlisten();
    };
  }, []);

  const handleInstallTool = async (toolId: ExternalToolId) => {
    setInstallingTool(toolId);
    setInstallProgress(null);
    try {
      await invoke<ExternalToolStatus>('install_external_tool', { toolId });
      await refreshStatus();
      showStatus(`${toolId === 'ludusavi' ? 'Ludusavi' : 'rclone'} installed.`, 'success');
    } catch (err) {
      showStatus(toErrorMessage(err), 'error');
    } finally {
      setInstallingTool(null);
      setInstallProgress(null);
    }
  };

  const buildProviderConfig = (): CloudProviderConfig => {
    switch (selectedProvider) {
      case 'drive':
        return { provider: 'drive' };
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
        remoteName: cloudRemoteName || 'aether-cloud',
        remotePath: cloudRemotePath || 'AetherCloud',
      });
      setStatus(snap);
      setCloudProvider(snap.provider);
      setCloudSavesEnabled(true);
      showStatus('Cloud provider connected and verified.', 'success');
    } catch (err) {
      showStatus(toErrorMessage(err), 'error');
    } finally {
      setAuthorizing(false);
    }
  };

  const handleCancelAuth = async () => {
    try {
      await cloudCancelAuth();
      showStatus('Authorization cancelled.', 'success');
    } catch (err) {
      showStatus(toErrorMessage(err), 'error');
    } finally {
      setAuthorizing(false);
    }
  };

  const handleTestConnection = async () => {
    setTesting(true);
    try {
      await cloudTestConnection();
      showStatus('Cloud connection verified.', 'success');
    } catch (err) {
      showStatus(toErrorMessage(err), 'error');
    } finally {
      setTesting(false);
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

  return (
    <div className="settings-group">
      <label className="settings-label">Cloud Saves</label>

      <div className="settings-toggle-row" title="Enable Cloud Saves sync controls and automatic exit backup">
        <span className="settings-toggle-text">Enable Cloud Saves</span>
        <label className="version-switch">
          <input type="checkbox" checked={cloudSavesEnabled} onChange={(e) => setCloudSavesEnabled(e.target.checked)} />
          <span></span>
        </label>
      </div>

      <div className="settings-sub-options">
        {renderToolRow(status?.ludusavi, 'ludusavi', 'Ludusavi')}
        {renderToolRow(status?.rclone, 'rclone', 'rclone')}
      </div>

      <div className="settings-sub-options">
        <div className="settings-toggle-row">
          <span className="settings-toggle-text">Cloud provider</span>
          <select
            aria-label="Cloud provider"
            className="settings-front-filter-select"
            value={selectedProvider}
            onChange={(e) => setSelectedProvider(e.target.value as CloudProviderId)}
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
            value={cloudRemotePath}
            onChange={(e) => setCloudRemotePath(e.target.value)}
            placeholder="AetherCloud"
          />
        </div>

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
            disabled={testing || authorizing || !cloudProvider || !toolsReady}
            onClick={() => void handleTestConnection()}
          >
            {testing ? 'Testing...' : 'Test connection'}
          </button>
        </div>
      </div>

      <div className="settings-toggle-row" title="Automatically back up saves when a managed game exits">
        <span className="settings-toggle-text">Auto-backup on game exit</span>
        <label className="version-switch">
          <input
            type="checkbox"
            checked={cloudAutoSyncOnExit}
            onChange={(e) => setCloudAutoSyncOnExit(e.target.checked)}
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
              onChange={(e) => setCloudIncludeSaves(e.target.checked)}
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
              onChange={(e) => setCloudIncludeAchievements(e.target.checked)}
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
              onChange={(e) => setCloudIncludePlaytime(e.target.checked)}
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
              onChange={(e) => setCloudIncludeLuaManifests(e.target.checked)}
            />
            <span></span>
          </label>
        </div>
      </div>
    </div>
  );
};
