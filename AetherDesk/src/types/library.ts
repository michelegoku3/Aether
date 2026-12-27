/** Why one `setManifestid` line cannot be used (mirrors the Rust enum). */
export type ManifestGidProblem = 'notDecimalUint64' | 'malformedCall';

/**
 * One malformed `setManifestid` line found in a game's Lua.
 *
 * A single bad line makes AetherDLL reject the whole file, so the game
 * silently loses every depot override until it is repaired — which is why the
 * Library card is marked and the version editor has to stay openable.
 */
export interface LuaManifestIssue {
  /** 1-based line number in the Lua file, as Steam's own error reports it. */
  line: number;
  /** Depot id read from the call, when the call was readable. */
  depotId: number | null;
  /** Offending argument exactly as written in the file. */
  rawValue: string;
  problem: ManifestGidProblem;
  /**
   * True when the call is executed by the script engine, which is what makes
   * AetherDLL reject the whole file. An inactive (commented) issue is a trap
   * for the next "enable updates", not a broken load.
   */
  active: boolean;
}
