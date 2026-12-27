import type { AppSettings } from '../../hooks/useSettings';
import type { CloudProviderId } from '../../types/cloud';
import { PROVIDER_OPTIONS } from './backupFormat';

interface BackupSetupTabProps {
  needsInitialSync: boolean;
  bannerDismissed: boolean;
  cloudReady: boolean;
  handleDismissBanner: () => void;
  cloudIncludeLuaManifests: boolean;
  cloudIncludeSaves: boolean;
  cloudIncludeAchievements: boolean;
  cloudIncludePlaytime: boolean;
  cloudAutoSyncOnExit: boolean;
  safetyRetention: number;
  persistCloudPatch: (patch: Partial<AppSettings>) => void;
  selectedProvider: Exclude<CloudProviderId, 'local'>;
  setSelectedProvider: (value: Exclude<CloudProviderId, 'local'>) => void;
  userEditedProviderRef: { current: boolean };
  remotePath: string;
  setRemotePath: (value: string) => void;
  settings: AppSettings | null;
  driveClientId: string;
  setDriveClientId: (value: string) => void;
  driveClientSecret: string;
  setDriveClientSecret: (value: string) => void;
  s3Endpoint: string;
  setS3Endpoint: (value: string) => void;
  s3Bucket: string;
  setS3Bucket: (value: string) => void;
  s3Region: string;
  setS3Region: (value: string) => void;
  s3AccessKey: string;
  setS3AccessKey: (value: string) => void;
  s3SecretKey: string;
  setS3SecretKey: (value: string) => void;
  webdavUrl: string;
  setWebdavUrl: (value: string) => void;
  webdavVendor: string;
  setWebdavVendor: (value: string) => void;
  webdavUser: string;
  setWebdavUser: (value: string) => void;
  webdavPass: string;
  setWebdavPass: (value: string) => void;
  isSelectedProviderConnected: boolean;
  authorizing: boolean;
  disconnecting: boolean;
  testing: boolean;
  isOAuth: boolean;
  configuredProvider: string;
  providerDisabledTitle: string | undefined;
  handleDisconnectProvider: () => Promise<void>;
  handleConnectProvider: () => Promise<void>;
  handleCancelAuth: () => Promise<void>;
  handleTestConnection: () => Promise<void>;
  transferringArchive: 'import' | 'export' | null;
  anySyncBusy: boolean;
  handleExportBackup: () => Promise<void>;
  handleImportBackup: () => Promise<void>;
  handleOpenBackupRoot: () => Promise<void>;
}

export function BackupSetupTab({
  needsInitialSync,
  bannerDismissed,
  cloudReady,
  handleDismissBanner,
  cloudIncludeLuaManifests,
  cloudIncludeSaves,
  cloudIncludeAchievements,
  cloudIncludePlaytime,
  cloudAutoSyncOnExit,
  safetyRetention,
  persistCloudPatch,
  selectedProvider,
  setSelectedProvider,
  userEditedProviderRef,
  remotePath,
  setRemotePath,
  settings,
  driveClientId,
  setDriveClientId,
  driveClientSecret,
  setDriveClientSecret,
  s3Endpoint,
  setS3Endpoint,
  s3Bucket,
  setS3Bucket,
  s3Region,
  setS3Region,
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
  isSelectedProviderConnected,
  authorizing,
  disconnecting,
  testing,
  isOAuth,
  configuredProvider,
  providerDisabledTitle,
  handleDisconnectProvider,
  handleConnectProvider,
  handleCancelAuth,
  handleTestConnection,
  transferringArchive,
  anySyncBusy,
  handleExportBackup,
  handleImportBackup,
  handleOpenBackupRoot,
}: BackupSetupTabProps) {
  return (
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
            <label className={`backup-scope-chip${cloudIncludeLuaManifests ? ' backup-scope-chip--active' : ''}`}>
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
            <label className={`backup-scope-chip${cloudIncludeAchievements ? ' backup-scope-chip--active' : ''}`}>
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

            <div className="settings-toggle-row" title="Maximum pre-restore local safety snapshots kept per game">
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
                Override Aether&apos;s built-in Google Drive OAuth client with your own Desktop OAuth credentials.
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
  );
}
