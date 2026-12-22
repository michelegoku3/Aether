import { useCallback, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getSettings, type AppSettings } from '../../hooks/useSettings';
import { useAcquisitionState } from '../../hooks/useAcquisitionState';
import { useLibraryGames } from '../../hooks/useLibraryGames';
import { useModalDismiss } from '../../hooks/useModalDismiss';
import type { StoreGameResult } from '../../hooks/useStoreSearch';
import type { LuaManifestRow } from '../../modals/SpecificVersionModal';
import { toast } from '../../ui/toastStore';
import { toErrorMessage } from '../../util/errors';

export type StoreDownloadSource = 'hubcap' | 'luatools' | 'ryuu' | 'depotbox';

interface Params {
  onRefreshUsage?: (forcedKey?: string) => Promise<void>;
}

interface ProviderRequest {
  command: string;
  args: Record<string, unknown>;
}

const apiKeyFor = (source: StoreDownloadSource, settings: AppSettings) =>
  source === 'hubcap'
    ? settings.hubcap_api_key
    : source === 'ryuu'
      ? settings.ryuu_api_key
      : source === 'depotbox'
        ? settings.depotbox_api_key
        : '';

export function useStoreDownload({ onRefreshUsage }: Params) {
  const { loadInstalledGames } = useLibraryGames();
  const [selectedGame, setSelectedGame] = useState<StoreGameResult | null>(null);
  const [source, setSource] = useState<StoreDownloadSource>('hubcap');
  const [showDepotBox, setShowDepotBox] = useState(false);
  const [luaToolsAvailable, setLuaToolsAvailable] = useState(false);
  const [isRequesting, setIsRequesting] = useState(false);
  const selectedAppIdRef = useRef<string | null>(null);
  const [versionGame, setVersionGame] = useState<StoreGameResult | null>(null);
  const [manifestRows, setManifestRows] = useState<LuaManifestRow[]>([]);
  const acquisition = useAcquisitionState(selectedGame ? Number(selectedGame.appId) : null);
  const isDownloading = isRequesting || acquisition.isActive;
  // Provider discovery is asynchronous; a click on a source button must win
  // over the default that resolves afterwards.
  const sourceTouched = useRef(false);
  const chooseSource = useCallback((next: StoreDownloadSource) => {
    sourceTouched.current = true;
    setSource(next);
  }, []);

  useModalDismiss(() => setSelectedGame(null), isDownloading);

  const closeDownload = useCallback(() => {
    if (!isDownloading) {
      selectedAppIdRef.current = null;
      setSelectedGame(null);
      setLuaToolsAvailable(false);
    }
  }, [isDownloading]);

  const openDownload = useCallback(async (game: StoreGameResult) => {
    const targetAppId = String(game.appId);
    selectedAppIdRef.current = targetAppId;
    setSelectedGame(game);
    setLuaToolsAvailable(Boolean(game.has_luatools_manifest));
    setIsRequesting(false);
    sourceTouched.current = false;

    try {
      const [settingsResult, authResult] = await Promise.allSettled([
        getSettings(),
        invoke<{ signedIn: boolean }>('get_luatools_auth_status'),
      ]);
      const luaToolsSignedIn = authResult.status === 'fulfilled' && Boolean(authResult.value?.signedIn);
      if (luaToolsSignedIn && selectedAppIdRef.current === targetAppId) {
        void Promise.resolve(
          invoke<Record<string, boolean>>('check_luatools_availability_bulk', { appIds: [Number(game.appId)] })
        )
          .then((map) => {
            if (selectedAppIdRef.current !== targetAppId || !map || typeof map !== 'object') return;
            const flag = map[targetAppId];
            if (typeof flag === 'boolean') {
              setLuaToolsAvailable(flag);
            }
          })
          .catch(() => {
            // Best-effort badge probe; never disrupts the download modal.
          });
      }
      if (settingsResult.status !== 'fulfilled') {
        if (!sourceTouched.current) setSource('hubcap');
        return;
      }
      const settings = settingsResult.value;
      const depotBoxVisible = Boolean(settings.show_depotbox_source);
      setShowDepotBox(depotBoxVisible);
      if (sourceTouched.current) return;
      if (settings.hubcap_api_key?.trim()) setSource('hubcap');
      else if (luaToolsSignedIn) setSource('luatools');
      else if (depotBoxVisible && settings.depotbox_api_key?.trim()) setSource('depotbox');
      else if (settings.ryuu_api_key?.trim()) setSource('ryuu');
      else setSource('hubcap');
    } catch {
      setShowDepotBox(false);
      if (!sourceTouched.current) setSource('hubcap');
    }
  }, []);

  const providerRequest = async (
    game: StoreGameResult,
    mode: 'latest' | 'specific'
  ): Promise<ProviderRequest | null> => {
    const settings = await getSettings();
    const apiKey = apiKeyFor(source, settings);
    if (source === 'hubcap' && (!apiKey || apiKey.trim() === '')) {
      toast.error('Please enter your Hubcap API key in Settings first.');
      return null;
    }
    if (source === 'ryuu' && (!apiKey || apiKey.trim() === '')) {
      toast.error('Please enter your Ryuu API key in Settings first.');
      return null;
    }
    if (source === 'depotbox' && (!apiKey || apiKey.trim() === '')) {
      toast.error('Please enter your DepotBox API key in Settings first.');
      return null;
    }
    if (!settings.steam_path?.trim()) {
      toast.error('Please specify the Steam path in Settings first.');
      return null;
    }

    const command =
      mode === 'latest'
        ? source === 'luatools'
          ? 'trigger_luatools_download'
          : source === 'ryuu'
            ? 'trigger_ryuu_download'
            : source === 'depotbox'
              ? 'trigger_depotbox_download'
              : 'trigger_hubcap_download'
        : source === 'luatools'
          ? 'prepare_luatools_specific_version_download'
          : source === 'ryuu'
            ? 'prepare_ryuu_specific_version_download'
            : source === 'depotbox'
              ? 'prepare_depotbox_specific_version_download'
              : 'prepare_specific_version_download';
    const args =
      source === 'luatools'
        ? { appId: Number(game.appId), gameName: game.name || null }
        : { appId: Number(game.appId), apiKey };
    return { command, args };
  };

  const downloadLatest = async () => {
    if (!selectedGame || isDownloading) return;
    setIsRequesting(true);
    try {
      const request = await providerRequest(selectedGame, 'latest');
      if (!request) {
        setIsRequesting(false);
        return;
      }
      const result = await invoke<string>(request.command, request.args);
      loadInstalledGames();
      setIsRequesting(false);
      setSelectedGame(null);
      toast.success(result);
      void onRefreshUsage?.();
    } catch (error) {
      toast.error(`Download failed: ${toErrorMessage(error)}`);
      setIsRequesting(false);
    }
  };

  const downloadSpecific = async () => {
    if (!selectedGame || isDownloading) return;
    setIsRequesting(true);
    try {
      const request = await providerRequest(selectedGame, 'specific');
      if (!request) {
        setIsRequesting(false);
        return;
      }
      const rows = await invoke<LuaManifestRow[]>(request.command, request.args);
      loadInstalledGames();
      setManifestRows((rows || []).map((row) => ({ ...row, manifestInput: '' })));
      setVersionGame(selectedGame);
      setSelectedGame(null);
      setIsRequesting(false);
      void onRefreshUsage?.();
    } catch (error) {
      toast.error(`Specific version setup failed: ${toErrorMessage(error)}`);
      setIsRequesting(false);
    }
  };

  const closeVersion = useCallback(() => {
    setVersionGame(null);
    setManifestRows([]);
  }, []);

  return {
    selectedGame,
    source,
    showDepotBox,
    luaToolsAvailable,
    isDownloading,
    acquisitionState: acquisition.snapshot,
    canCancel: acquisition.canCancel,
    cancelDownload: acquisition.cancel,
    versionGame,
    manifestRows,
    setSource: chooseSource,
    openDownload,
    closeDownload,
    downloadLatest,
    downloadSpecific,
    closeVersion,
  };
}
