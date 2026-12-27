import { useCallback, useEffect, useRef, useState } from 'react';
import { getSteamAccounts, type SteamAccount } from './libraryBanner';

export function useSteamAccounts(active: boolean) {
  const [steamAccounts, setSteamAccounts] = useState<SteamAccount[]>([]);
  const [steamAccountsLoaded, setSteamAccountsLoaded] = useState(false);
  const [steamAccountsError, setSteamAccountsError] = useState(false);

  // The account list is read from loginusers.vdf, which Steam rewrites when a
  // user signs in, signs out or adds an account. It is therefore refreshed on
  // mount, whenever the window regains focus, after a save and after a Steam
  // path change. The sequence guard keeps a slow, older read from overwriting a
  // newer one (and from resurrecting an error the newer read already cleared).
  const steamAccountsRequest = useRef(0);
  const reloadSteamAccounts = useCallback(async () => {
    const request = (steamAccountsRequest.current += 1);
    try {
      const accounts = await getSteamAccounts();
      if (request !== steamAccountsRequest.current) return;
      setSteamAccounts(accounts);
      setSteamAccountsError(false);
    } catch (err) {
      if (request !== steamAccountsRequest.current) return;
      setSteamAccountsError(true);
      console.warn('[settings] failed to load Steam accounts:', err);
    } finally {
      if (request === steamAccountsRequest.current) setSteamAccountsLoaded(true);
    }
  }, []);

  // A Steam sign-in/sign-out happens in another window: refresh the picker on
  // focus instead of polling loginusers.vdf in the background.
  useEffect(() => {
    if (!active) return;
    const onWindowFocus = () => void reloadSteamAccounts();
    window.addEventListener('focus', onWindowFocus);
    return () => window.removeEventListener('focus', onWindowFocus);
  }, [active, reloadSteamAccounts]);

  return { steamAccounts, steamAccountsLoaded, steamAccountsError, reloadSteamAccounts };
}
