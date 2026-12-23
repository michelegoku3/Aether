import { invoke } from '@tauri-apps/api/core';
import { toast } from '../ui/toastStore';

/**
 * Checks whether a Steam game is currently running (via Steam registry or an
 * active executable inside its install folder). Shows an error toast when
 * running so the caller can abort before opening a mutating modal.
 *
 * Fails open on probe errors: the backend mutation command still enforces the
 * authoritative running-game guard.
 */
export const checkGameRunning = async (appId: number | string, gameName: string): Promise<boolean> => {
  try {
    const running = await invoke<boolean>('is_game_running', { appId: Number(appId) });
    if (running) {
      toast.error(`${gameName} is currently running. Close the game and try again.`);
      return true;
    }
  } catch {
    // Advisory frontend preflight; backend command guard remains authoritative.
  }
  return false;
};
