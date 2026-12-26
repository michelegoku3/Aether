export type DlcKind = 'entitlement' | 'depot';

export type DlcLocalStatus = 'installed' | 'added' | 'disabled' | 'needsManifest' | 'missing' | 'unreleased';

export type DlcApplyMode = 'entitlement' | 'luaToolsSingle' | 'bundleExtract';

export type DlcBundleSource = 'hubcap' | 'ryuu' | 'luaTools' | 'depotBox';

export type DlcUnlockerKind = 'smokeApi' | 'creamApi';

export type InstalledUnlockerKind = 'none' | 'smokeApi' | 'creamApi';

export interface SteamDlcTargetGame {
  id: number;
  name: string;
  appId: string;
  installDir: string;
  libraryPath: string;
  gamePath: string;
  installed: boolean;
  installing: boolean;
  hasLua: boolean;
  isDlcOnlyLua: boolean;
}

export interface DlcDepotMeta {
  depotId: number;
  manifestGid: string | null;
  sizeBytes: number | null;
  osList: string | null;
  hasKey: boolean;
  hasLocalManifest: boolean;
  installedInAcf: boolean;
}

export interface DlcCatalogEntry {
  appId: number;
  name: string;
  imageUrl: string;
  kind: DlcKind;
  status: DlcLocalStatus;
  sizeBytes: number | null;
  depots: DlcDepotMeta[];
  inLuaActive: boolean;
  inLuaDisabled: boolean;
  disabledInSteamAcf: boolean;
}

export interface DlcUnlockerStatus {
  installedKind: InstalledUnlockerKind;
  gameDirExists: boolean;
  steamApi32Count: number;
  steamApi64Count: number;
  backupCount: number;
  canInstall: boolean;
  cachedSmokeapi: boolean;
  cachedCreamapi: boolean;
}

export interface GameDlcCatalogResponse {
  baseAppId: number;
  baseName: string;
  hasLua: boolean;
  isDlcOnlyLua: boolean;
  installed: boolean;
  gamePath: string;
  dlcs: DlcCatalogEntry[];
  unlockerStatus: DlcUnlockerStatus;
}

export interface DlcApplyOutcome {
  addedDlcs: number;
  addedDepots: number;
  stagedManifests: number;
  missingKeysDlcs: number[];
  isDlcOnlyLua: boolean;
  message: string;
}

export interface DlcMutationOutcome {
  changedLines: number;
  deletedEmptyFile: boolean;
  message: string;
}

export interface LuaToolsDlcDepotInfo {
  depotId: string;
  language?: string | null;
  oslist?: string | null;
  included: boolean;
}

export interface LuaToolsDlcInfo {
  appid: string;
  name?: string | null;
  depotCount: number;
  haveCount: number;
  missingCount: number;
  depots: LuaToolsDlcDepotInfo[];
  canGenerate: boolean;
}

export interface DlcUnlockerOutcome {
  installedKind: InstalledUnlockerKind;
  updatedDlls: number;
  message: string;
}
