import { invoke } from '@tauri-apps/api/core';

let elevated = false;

const PERMISSION_ERROR_MARKERS = [
  'access is denied',
  'access denied',
  'permission denied',
  'os error 5',
  'os error 740',
  'requires elevation',
  'unauthorizedaccess',
  'run aetherdesk elevated',
  'restart aetherdesk as administrator',
];

const CANCELLED_MARKERS = ['was cancelled', 'cancelled by the user'];

/** Queries the backend once at startup for whether the process is already elevated. */
export const initElevationStatus = async (): Promise<boolean> => {
  try {
    elevated = await invoke<boolean>('is_running_elevated');
  } catch {
    elevated = false;
  }
  return elevated;
};

/** Returns the cached elevation state of the current AetherDesk process. */
export const isRunningElevated = (): boolean => elevated;

/**
 * Returns `true` when an error message indicates a Windows permission / UAC
 * failure where restarting AetherDesk as Administrator can resolve the issue.
 */
export const isPermissionErrorMessage = (text: string): boolean => {
  const lower = text.toLowerCase();
  if (CANCELLED_MARKERS.some((marker) => lower.includes(marker))) {
    return false;
  }
  return PERMISSION_ERROR_MARKERS.some((marker) => lower.includes(marker));
};

/** Requests an elevated relaunch of AetherDesk via UAC. */
export const relaunchAsAdmin = async (): Promise<void> => {
  await invoke<void>('relaunch_as_admin');
};
