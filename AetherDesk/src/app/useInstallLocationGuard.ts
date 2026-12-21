import { useCallback, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';

export interface InstallLocationStatus {
  valid: boolean;
  installRoot: string;
  protectedFolder: string | null;
}

/**
 * Startup guard that blocks the UI when AetherDesk runs directly from a
 * protected user folder (Desktop, Downloads, Documents, Home, AppData) or a
 * drive root. Fails open on IPC errors so a transient failure never locks out
 * a valid installation.
 */
export function useInstallLocationGuard() {
  const [status, setStatus] = useState<InstallLocationStatus | null>(null);

  const checkInstallLocation = useCallback(async () => {
    try {
      const next = await invoke<InstallLocationStatus>('get_install_location_status');
      setStatus(next);
    } catch (error) {
      console.warn('[startup] Install-location check failed:', error);
    }
  }, []);

  const openFolder = useCallback(async () => {
    try {
      await invoke('open_app_folder');
    } catch (error) {
      console.warn('[startup] Failed to open install folder:', error);
    }
  }, []);

  const closeApp = useCallback(async () => {
    try {
      await invoke('force_close_window');
    } catch (error) {
      console.warn('[startup] Failed to close window:', error);
    }
  }, []);

  const blocked = status !== null && !status.valid;

  return {
    blocked,
    status,
    checkInstallLocation,
    openFolder,
    closeApp,
  };
}
