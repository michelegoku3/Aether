/** Report returned by the backend `sync_hubcap_game_manifest` command. */
export interface GameManifestSyncReport {
  appId: number;
  pins: number;
  missing: number;
  generated: number;
  installed: number;
  restored?: number;
  skipped: boolean;
  /**
   * `InstalledDepots` entries restored to the manifest actually on disk.
   * Steam computes its download/update delta from that GID, so a stale one
   * blocks every download with a generic connection error even when all
   * pinned manifests are local.
   */
  acfRepaired: number;
  /** Set when the Lua has a malformed pin: the repair cannot run until it is fixed. */
  invalidPinLine?: number | null;
}

/**
 * Confirmation body for removing an installed game's Lua.
 *
 * The Lua is the DLL's ownership/depot trigger, not the game's install: a
 * legitimate owner who used it for DLC goes back to the base game, while an
 * unowned install loses access to the content Steam already downloaded.
 */
export const removeLuaWarning = (name: string) =>
  `This deletes the Lua for ${name} from Steam's stplug-in folder.\n\n` +
  "If you don't legitimately own this game on Steam, it will show as PURCHASE and can no longer be launched or updated until the Lua is installed again. If you own it, the game keeps working, but any DLC the Lua unlocked will show as PURCHASE.\n\n" +
  'You can install the Lua again later from the Store.\n\nContinue?';

/**
 * Human-readable one-liner for the per-game repair report, with its severity.
 *
 * A Lua that cannot load is a failure of the repair, not a success: it is
 * reported as an error so the Library alert shows it in red, and it names the
 * action that fixes it (Modify) instead of leaving the user at a dead end.
 */
export const summarizeManifestRepair = (
  report: GameManifestSyncReport
): { text: string; type: 'info' | 'success' | 'error' } => {
  if (report.invalidPinLine) {
    return {
      text: `This game's Lua has an invalid pin at line ${report.invalidPinLine}, so AetherDLL ignores the whole file. Open Modify and repair that line.`,
      type: 'error',
    };
  }
  const acfNote =
    report.acfRepaired > 0
      ? `Restored Steam's install record for ${report.acfRepaired} depot(s) pointing at a manifest that no longer exists. `
      : '';
  if (report.skipped || report.pins === 0) {
    return {
      text: `${acfNote}No manifest pins found for this game.`,
      type: report.acfRepaired > 0 ? 'success' : 'info',
    };
  }
  const restored = report.restored ?? 0;
  if (report.generated === 0) {
    if (restored > 0) {
      return {
        text: `${acfNote}Restored ${restored} of ${report.pins} pinned manifest(s) from local backup into depotcache.`,
        type: 'success',
      };
    }
    return {
      text: `${acfNote}All ${report.pins} pinned manifest(s) are already in depotcache; nothing to repair.`,
      type: 'success',
    };
  }
  if (restored > 0) {
    return {
      text: `${acfNote}Restored ${restored} from local backup and repaired ${report.generated} of ${report.pins} pinned manifest(s).`,
      type: 'success',
    };
  }
  return {
    text: `${acfNote}Repaired ${report.generated} of ${report.pins} pinned manifest(s) and installed ${report.installed} into depotcache.`,
    type: 'success',
  };
};

/** Report returned by the backend `export_game_bundle` command. */
export interface GameBundleExportReport {
  /** Absolute path of the ZIP written into Downloads. */
  path: string;
  pins: number;
  manifestsIncluded: number;
  manifestsGenerated: number;
  /** Pins with no manifest anywhere, as `depot:gid`. */
  manifestsMissing: string[];
  generationError?: string | null;
}

export interface GameUpdateStateRepairReport {
  appId: number;
  filesUpdated: number;
  message: string;
}

export interface GameDownloadStagingRepairReport {
  appId: number;
  dirsRemoved: number;
  filesRemoved: number;
  message: string;
}

export type OfflineRepairAction = 'reset-update' | 'clear-staging';

/**
 * One-liner for the bundle export, with its severity.
 *
 * Missing pins are not a failure — the ZIP still holds the Lua and every
 * manifest that exists — but they must be named: the user asked for a copy of
 * the game's pinned files and would otherwise believe it is complete.
 */
export const summarizeBundleExport = (report: GameBundleExportReport): { text: string; type: 'info' | 'success' } => {
  const contents =
    report.manifestsIncluded === 0
      ? 'the Lua only'
      : `${report.manifestsIncluded} of ${report.pins} pinned manifest(s)` +
        (report.manifestsGenerated > 0 ? `, ${report.manifestsGenerated} generated via Hubcap` : '');
  const parts = [`Saved ${report.path} (${contents}).`];
  if (report.manifestsMissing.length > 0) {
    parts.push(
      `${report.manifestsMissing.length} pinned manifest(s) are missing` +
        (report.generationError ? ` and could not be generated: ${report.generationError}` : ' and were not included') +
        '.'
    );
  }
  return {
    text: parts.join(' '),
    type: report.manifestsMissing.length > 0 ? 'info' : 'success',
  };
};

/**
 * Failure of the per-game update toggle, phrased for the person who has to
 * solve it.
 *
 * The backend refuses to enable updates while the Lua holds a malformed pin
 * (enabling them would comment the pins back in and hand Steam a file
 * AetherDLL cannot load), so the message must point at the repair instead of
 * leaving a raw command error with no next step.
 */
export const describeUpdateToggleFailure = (error: string, enabling: boolean): string => {
  const action = enabling ? 'enable' : 'disable';
  if (/Invalid setManifestid call at Lua line (\d+)/.test(error)) {
    const detail = error.endsWith('.') ? error : `${error}.`;
    return `Cannot ${action} updates for this game: ${detail} Open Modify and repair that line first.`;
  }
  return `Could not update version pin state: ${error}`;
};
