import React, { useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { SteamCheckStatus } from './types';
import type { AppInfoRepair } from '../../types/steam';
import { toErrorMessage } from '../../util/errors';
import { FolderIcon } from '../../ui/icons';
import { SteamCloseConfirmModal } from '../../modals/SteamCloseConfirmModal';
import { SettingsLibrarySection } from './SettingsLibrarySection';
import type { SteamAccount } from './libraryBanner';

interface SettingsSteamSectionProps {
  steamPath: string;
  setSteamPath: (value: string) => void;
  steamCheck: SteamCheckStatus;
  onBrowseSteamFolder: () => Promise<void>;
  onDetectSteamPath: () => Promise<void>;
  presenceDefaultShowOnline: boolean;
  setPresenceDefaultShowOnline: (value: boolean) => void;
  customGameName: string;
  setCustomGameName: (value: string) => void;
  libraryEnabled: boolean;
  setLibraryEnabled: (value: boolean) => void;
  libraryAppIds: string;
  setLibraryAppIds: (value: string) => void;
  librarySteamId: string;
  setLibrarySteamId: (value: string) => void;
  steamStoreAddButton: boolean;
  setSteamStoreAddButton: (value: boolean) => void;
  steamAccounts: SteamAccount[];
  steamAccountsLoaded: boolean;
  steamAccountsError: boolean;
  showStatus: (message: string, kind: 'success' | 'error') => void;
}

/**
 * Steam-facing settings: the client-adjacent options, kept together and apart
 * from the Aether-specific switches.
 */
export const SettingsSteamSection: React.FC<SettingsSteamSectionProps> = ({
  steamPath,
  setSteamPath,
  steamCheck,
  onBrowseSteamFolder,
  onDetectSteamPath,
  presenceDefaultShowOnline,
  setPresenceDefaultShowOnline,
  customGameName,
  setCustomGameName,
  libraryEnabled,
  setLibraryEnabled,
  libraryAppIds,
  setLibraryAppIds,
  librarySteamId,
  setLibrarySteamId,
  steamStoreAddButton,
  setSteamStoreAddButton,
  steamAccounts,
  steamAccountsLoaded,
  steamAccountsError,
  showStatus,
}) => {
  const [confirmSteamClose, setConfirmSteamClose] = useState(false);

  // Steam owns its appinfo cache while it runs and rewrites it on exit, so the
  // rename runs with Steam closed: if Steam is open, the backend refuses with
  // STEAM_RUNNING: and we ask via SteamCloseConfirmModal before closing it.
  const repairAppInfoCache = async (allowSteamKill = false) => {
    setConfirmSteamClose(false);
    try {
      const result = await invoke<AppInfoRepair>('repair_appinfo_cache', { allowSteamKill });
      showStatus(
        `Steam metadata cache moved to ${result.backupPath} (${result.bytes} bytes). Steam rebuilds it on the next start.`,
        'success'
      );
    } catch (err: unknown) {
      const msg = toErrorMessage(err);
      if (!allowSteamKill && msg.startsWith('STEAM_RUNNING:')) {
        setConfirmSteamClose(true);
      } else {
        showStatus(`Failed to repair the Steam metadata cache: ${msg}`, 'error');
      }
    }
  };

  return (
    <div className="settings-group">
      <label className="settings-label">Steam</label>
      <div className="settings-toggle-row settings-field-column">
        <span className="settings-toggle-text">Steam Installation Path</span>
        <div className="settings-input-wrap">
          <input
            type="text"
            placeholder="C:\Program Files (x86)\Steam"
            value={steamPath}
            onChange={(e) => setSteamPath(e.target.value)}
            className="settings-input"
          />
          <button
            type="button"
            className="settings-input-eye"
            title="Browse for the Steam folder"
            aria-label="Browse for the Steam folder"
            onClick={() => void onBrowseSteamFolder()}
          >
            <FolderIcon size={16} />
          </button>
        </div>
        {steamCheck.state !== 'idle' && (
          <p className={`settings-desc steam-path-status steam-path-${steamCheck.state}`}>{steamCheck.message}</p>
        )}
      </div>

      <div className="settings-toggle-row">
        <span className="settings-toggle-text">Detect Steam automatically</span>
        <button
          type="button"
          className="settings-small-btn settings-action-btn"
          onClick={() => void onDetectSteamPath()}
        >
          Auto Detect
        </button>
      </div>

      <div className="settings-toggle-row">
        <span className="settings-toggle-text">Repair Steam metadata cache</span>
        <button
          type="button"
          className="settings-small-btn settings-action-btn"
          title="Closes Steam if running; the cache is rebuilt on the next start and the old file is kept as a backup."
          onClick={() => void repairAppInfoCache(false)}
        >
          Repair Cache
        </button>
      </div>

      <div className="settings-toggle-row">
        <span className="settings-toggle-text">Show every game you are playing to friends</span>
        <label className="version-switch">
          <input
            type="checkbox"
            checked={presenceDefaultShowOnline}
            onChange={(e) => setPresenceDefaultShowOnline(e.target.checked)}
          />
          <span></span>
        </label>
      </div>

      {presenceDefaultShowOnline && (
        <div className="settings-sub-options">
          <div className="settings-toggle-row settings-field-column">
            <span className="settings-toggle-text">Custom game display name</span>
            <div className="settings-input-wrap">
              <input
                type="text"
                className="settings-input"
                placeholder="Enter custom name (e.g. Aether)"
                value={customGameName}
                onChange={(e) => setCustomGameName(e.target.value)}
              />
              {customGameName && (
                <button
                  type="button"
                  className="settings-input-eye settings-input-clear"
                  title="Clear custom game name"
                  aria-label="Clear custom game name"
                  onClick={() => setCustomGameName('')}
                >
                  &times;
                </button>
              )}
            </div>
          </div>
        </div>
      )}

      <SettingsLibrarySection
        enabled={libraryEnabled}
        setEnabled={setLibraryEnabled}
        appIds={libraryAppIds}
        setAppIds={setLibraryAppIds}
        steamId={librarySteamId}
        setSteamId={setLibrarySteamId}
        accounts={steamAccounts}
        accountsLoaded={steamAccountsLoaded}
        accountsError={steamAccountsError}
      />

      <div className="settings-toggle-row">
        <span className="settings-toggle-text">Show &quot;Add&quot; button on Steam Store pages</span>
        <label className="version-switch">
          <input
            type="checkbox"
            checked={steamStoreAddButton}
            onChange={(e) => setSteamStoreAddButton(e.target.checked)}
          />
          <span></span>
        </label>
      </div>

      {confirmSteamClose && (
        <SteamCloseConfirmModal
          onConfirm={() => void repairAppInfoCache(true)}
          onCancel={() => setConfirmSteamClose(false)}
        />
      )}
    </div>
  );
};
