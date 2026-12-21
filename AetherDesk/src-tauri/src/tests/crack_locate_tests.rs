//! Unit tests for crack target resolution (locate.rs).
//!
//! Pins support for:
//! - Hierarchical cracks (folders): keep the usual suffix-matching.
//! - Flat cracks (`is_flat_crack = true`): recursive search and replacement
//!   of every matching file in any subfolder.
//! - Counterpart-free files: the fallback base is the game's real root, which
//!   for a wrapper-packaged install (`common/<name>/<name>/game.exe`) is the
//!   inner folder, not Steam's `installdir` folder. The descent needs a signal
//!   (the only entry, a name equal to the installdir, or the game's own
//!   executable inside) and stops when the installdir itself holds one.

use crate::crack::locate::{
    resolve_file_target, resolve_file_targets, resolve_staged_targets, ResolutionStrategy,
};
use std::fs;
use std::path::{Path, PathBuf};

/// The reported shape: Steam creates `steamapps/common/<name>/` (`<name>` is the
/// ACF `installdir`, here "How to Fish") and the real game lives in a folder
/// with the same name inside it.
const WRAPPER: &str = "How to Fish";

/// Builds that install under `common` and returns `(installdir, real game
/// folder)`. The game is a Unity x64 layout: the exe sits in the inner folder
/// and the Steam API DLL under `<Game>_Data\Plugins\x86_64`.
fn wrapped_game(common: &Path) -> (PathBuf, PathBuf) {
    let installdir = common.join(WRAPPER);
    let inner = installdir.join(WRAPPER);
    let plugins = inner
        .join("How to Fish_Data")
        .join("Plugins")
        .join("x86_64");
    fs::create_dir_all(&plugins).unwrap();
    fs::write(inner.join("How to Fish.exe"), b"MZ fake").unwrap();
    fs::write(plugins.join("steam_api64.dll"), b"pristine").unwrap();
    (installdir, inner)
}

#[test]
fn test_resolve_file_targets_hierarchical_crack() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path();

    // With is_flat_crack = false, use the standard logic
    let rel = Path::new("files").join("Binaries").join("steam_api64.dll");
    let targets = resolve_file_targets(&rel, game_root, false);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0], resolve_file_target(&rel, game_root));
}

#[test]
fn test_resolve_file_targets_flat_crack_no_match_falls_back_to_root() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path();

    let rel = Path::new("OnlineFix.ini");
    let targets = resolve_file_targets(rel, game_root, true);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0], game_root.join("OnlineFix.ini"));
}

#[test]
fn test_resolve_file_targets_flat_crack_matches_subdirs() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path();

    // Create two identical files in two different subfolders
    let dir1 = game_root.join("Binaries").join("Win64");
    let dir2 = game_root.join("Engine").join("Binaries");
    fs::create_dir_all(&dir1).unwrap();
    fs::create_dir_all(&dir2).unwrap();

    let file1 = dir1.join("steam_api64.dll");
    let file2 = dir2.join("steam_api64.dll");
    fs::write(&file1, "test1").unwrap();
    fs::write(&file2, "test2").unwrap();

    let rel = Path::new("steam_api64.dll");
    let mut targets = resolve_file_targets(rel, game_root, true);
    targets.sort();

    let mut expected = vec![file1, file2];
    expected.sort();

    assert_eq!(targets, expected);
}

/// A crack file that exists nowhere in the game belongs next to the game, not
/// in Steam's wrapper folder: `common/<name>/<name>/game.exe` means the file
/// lands in the inner `<name>`.
#[test]
fn test_counterpart_free_flat_crack_lands_in_the_wrapped_game_root() {
    let temp_dir = tempfile_tempdir();
    let (game_root, inner) = wrapped_game(temp_dir.path());

    let rel = Path::new("OnlineFix.ini");
    let targets = resolve_file_targets(rel, &game_root, true);

    assert_eq!(targets, vec![inner.join("OnlineFix.ini")]);
}

/// Same rule for a crack archive that carries a folder: the folder is resolved
/// against the real game root, so it merges where the game actually keeps it.
#[test]
fn test_counterpart_free_folder_crack_merges_into_the_wrapped_game_root() {
    let temp_dir = tempfile_tempdir();
    let (game_root, inner) = wrapped_game(temp_dir.path());
    fs::create_dir_all(inner.join("Binaries")).unwrap();

    let rel = Path::new("Binaries").join("extra.dll");
    let targets = resolve_file_targets(&rel, &game_root, false);

    assert_eq!(targets, vec![inner.join("Binaries").join("extra.dll")]);
}

/// Wrapper folders can be nested more than once; the descent follows them.
#[test]
fn test_counterpart_free_file_reaches_a_doubly_wrapped_game_root() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path().join("A");
    let inner = game_root.join("A");
    fs::create_dir_all(&inner).unwrap();
    fs::write(inner.join("Game.exe"), b"MZ fake").unwrap();

    let rel = Path::new("OnlineFix.ini");
    let targets = resolve_file_targets(rel, &game_root, true);

    assert_eq!(targets, vec![inner.join("OnlineFix.ini")]);
}

/// A stray file next to the wrapper (a repack note, or a crack file left by an
/// older build) is not enough to give up: the folder is named like the
/// installdir, the double-folder packaging convention, so the game is inside.
#[test]
fn test_stray_file_next_to_a_like_named_wrapper_still_descends() {
    let temp_dir = tempfile_tempdir();
    let (game_root, inner) = wrapped_game(temp_dir.path());
    fs::write(
        game_root.join("OnlineFix.ini"),
        b"[crack left by an older build]",
    )
    .unwrap();

    let rel = Path::new("steam_appid.txt");
    let targets = resolve_file_targets(rel, &game_root, true);

    assert_eq!(targets, vec![inner.join("steam_appid.txt")]);
}

/// The folder name is not the only signal: a folder holding the game's own
/// executable is the game root even when the folder is named differently.
#[test]
fn test_wrapper_folder_holding_the_game_exe_descends_when_named_differently() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path().join(WRAPPER);
    let inner = game_root.join("ActualGame");
    fs::create_dir_all(&inner).unwrap();
    fs::write(inner.join("How to Fish.exe"), b"MZ fake").unwrap();
    fs::write(game_root.join("readme.txt"), b"repack notes").unwrap();

    let rel = Path::new("steam_appid.txt");
    let targets = resolve_file_targets(rel, &game_root, true);

    assert_eq!(targets, vec![inner.join("steam_appid.txt")]);
}

/// Guard: an executable at the installdir level means the game may live there,
/// so a folder named like the installdir that also holds the game's executable
/// must not steal the files.
#[test]
fn test_installdir_with_its_own_exe_never_descends() {
    let temp_dir = tempfile_tempdir();
    let (game_root, _inner) = wrapped_game(temp_dir.path());
    fs::write(game_root.join("How to Fish.exe"), b"MZ shipping exe").unwrap();

    let rel = Path::new("steam_appid.txt");
    let targets = resolve_file_targets(rel, &game_root, true);

    assert_eq!(targets, vec![game_root.join("steam_appid.txt")]);
}

/// Guard: without a signal that the folder holds the game - it is not named
/// like the installdir and holds no executable of the game - the base stays the
/// installdir. This is the residual gap, and no removal can close it, because
/// the folder itself carries no signal.
#[test]
fn test_folder_without_a_game_signal_keeps_the_installdir_as_base() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path().join(WRAPPER);
    fs::create_dir_all(game_root.join("Redist")).unwrap();
    fs::write(
        game_root.join("Redist").join("vc_redist.x64.exe"),
        b"MZ redist",
    )
    .unwrap();
    fs::write(
        game_root.join("OnlineFix.ini"),
        b"[crack left by an older build]",
    )
    .unwrap();

    let rel = Path::new("steam_appid.txt");
    let targets = resolve_file_targets(rel, &game_root, true);

    assert_eq!(targets, vec![game_root.join("steam_appid.txt")]);
}

/// A crack file placed inside a new subdirectory under an existing game
/// directory keeps that new subdirectory instead of flattening to the root.
#[test]
fn test_resolve_file_target_preserves_new_subdir_under_existing_game_folder() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path();
    fs::create_dir_all(game_root.join("Binaries").join("Win64")).unwrap();

    let rel = Path::new("Crack")
        .join("Binaries")
        .join("Win64")
        .join("steam_settings")
        .join("configs.user.ini");
    let target = resolve_file_target(&rel, game_root);

    assert_eq!(
        target,
        game_root
            .join("Binaries")
            .join("Win64")
            .join("steam_settings")
            .join("configs.user.ini")
    );
}

#[test]
fn test_resolve_staged_targets_reports_strategy_for_each_shape() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path();
    fs::write(game_root.join("ACMirage.exe"), b"MZ").unwrap();

    let flat = resolve_staged_targets(&[PathBuf::from("OnlineFix.ini")], game_root);
    assert_eq!(flat.strategy, ResolutionStrategy::Flat);
    assert_eq!(flat.content_root, game_root);

    let anchored = resolve_staged_targets(
        &[
            PathBuf::from("files/ACMirage.exe"),
            PathBuf::from("files/RUNE/uplay_r264.dll"),
            PathBuf::from("rune.nfo"),
        ],
        game_root,
    );
    assert_eq!(
        anchored.strategy,
        ResolutionStrategy::AnchoredPrefix {
            prefix: PathBuf::from("files"),
            target_base: game_root.to_path_buf(),
            binary_matches: 1,
            file_matches: 1,
            dir_matches: 0,
            covered_files: 2,
        }
    );
    assert!(anchored.entries[0].within_anchor);
    assert!(anchored.entries[1].within_anchor);
    assert!(!anchored.entries[2].within_anchor);

    let direct = resolve_staged_targets(
        &[
            PathBuf::from("OnlineFix.ini"),
            PathBuf::from("steam_settings/configs.user.ini"),
        ],
        game_root,
    );
    assert_eq!(direct.strategy, ResolutionStrategy::DirectRelative);
}

#[test]
fn test_resolve_staged_targets_anchors_into_subdir_when_installdir_has_siblings() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path();
    let gtaiv = game_root.join("GTAIV");
    fs::create_dir_all(&gtaiv).unwrap();
    fs::create_dir_all(game_root.join("Redistributables")).unwrap();
    fs::write(gtaiv.join("GTAIV.exe"), b"MZ").unwrap();

    let resolved = resolve_staged_targets(
        &[
            PathBuf::from("files/1911.dll"),
            PathBuf::from("files/GTAIV.exe"),
            PathBuf::from("rzr-grandtheftauto4v12059.nfo"),
        ],
        game_root,
    );
    assert_eq!(
        resolved.strategy,
        ResolutionStrategy::AnchoredPrefix {
            prefix: PathBuf::from("files"),
            target_base: gtaiv.clone(),
            binary_matches: 1,
            file_matches: 1,
            dir_matches: 0,
            covered_files: 2,
        }
    );
    assert_eq!(resolved.entries[0].targets, vec![gtaiv.join("1911.dll")]);
    assert_eq!(resolved.entries[1].targets, vec![gtaiv.join("GTAIV.exe")]);
    assert_eq!(
        resolved.entries[2].targets,
        vec![gtaiv.join("rzr-grandtheftauto4v12059.nfo")]
    );
}

#[test]
fn test_resolve_staged_targets_prefers_binary_wrapper_over_flattened_asset_leftovers() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path();
    fs::write(game_root.join("ACMirage.exe"), b"MZ").unwrap();
    fs::write(game_root.join("upc_r2_loader64.dll"), b"MZ").unwrap();
    // Stale flattened files left behind in game_root by an older crack apply
    // (surviving Steam file verification, which never deletes untracked files).
    fs::write(game_root.join("rune.cfg"), b"old").unwrap();
    fs::write(game_root.join("uplay_r264.dll"), b"old").unwrap();
    fs::write(game_root.join("rune.nfo"), b"old").unwrap();
    fs::write(game_root.join("avatar_64.png"), b"png").unwrap();
    fs::write(game_root.join("avatar_128.png"), b"png").unwrap();
    fs::write(game_root.join("avatar_256.png"), b"png").unwrap();

    let staged = vec![
        PathBuf::from("files/ACMirage.exe"),
        PathBuf::from("files/upc_r2_loader64.dll"),
        PathBuf::from("files/RUNE/rune.cfg"),
        PathBuf::from("files/RUNE/uplay_r264.dll"),
        PathBuf::from("files/RUNE/cache/avatars/avatar_64.png"),
        PathBuf::from("files/RUNE/cache/avatars/avatar_128.png"),
        PathBuf::from("files/RUNE/cache/avatars/avatar_256.png"),
        PathBuf::from("rune.nfo"),
    ];

    let resolved = resolve_staged_targets(&staged, game_root);
    let targets_by_rel: std::collections::HashMap<PathBuf, Vec<PathBuf>> = resolved
        .entries
        .into_iter()
        .map(|entry| (entry.archive_rel, entry.targets))
        .collect();

    assert_eq!(
        targets_by_rel[&PathBuf::from("files/ACMirage.exe")],
        vec![game_root.join("ACMirage.exe")]
    );
    assert_eq!(
        targets_by_rel[&PathBuf::from("files/RUNE/uplay_r264.dll")],
        vec![game_root.join("RUNE").join("uplay_r264.dll")]
    );
    assert_eq!(
        targets_by_rel[&PathBuf::from("files/RUNE/rune.cfg")],
        vec![game_root.join("RUNE").join("rune.cfg")]
    );
    assert_eq!(
        targets_by_rel[&PathBuf::from("files/RUNE/cache/avatars/avatar_64.png")],
        vec![game_root
            .join("RUNE")
            .join("cache")
            .join("avatars")
            .join("avatar_64.png")]
    );
}

#[test]
fn test_resolve_staged_targets_prefers_nested_binary_wrapper_over_matching_readme() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path();
    fs::write(game_root.join("game.exe"), b"MZ").unwrap();
    fs::write(game_root.join("steam_api64.dll"), b"MZ").unwrap();
    fs::write(game_root.join("readme.txt"), b"game readme").unwrap();

    let staged = vec![
        PathBuf::from("Release/readme.txt"),
        PathBuf::from("Release/Crack/game.exe"),
        PathBuf::from("Release/Crack/steam_api64.dll"),
        PathBuf::from("Release/Crack/steam_settings/configs.user.ini"),
    ];

    let resolved = resolve_staged_targets(&staged, game_root);
    let targets_by_rel: std::collections::HashMap<PathBuf, Vec<PathBuf>> = resolved
        .entries
        .into_iter()
        .map(|entry| (entry.archive_rel, entry.targets))
        .collect();

    assert_eq!(
        targets_by_rel[&PathBuf::from("Release/Crack/game.exe")],
        vec![game_root.join("game.exe")]
    );
    assert_eq!(
        targets_by_rel[&PathBuf::from("Release/Crack/steam_api64.dll")],
        vec![game_root.join("steam_api64.dll")]
    );
    assert_eq!(
        targets_by_rel[&PathBuf::from("Release/Crack/steam_settings/configs.user.ini")],
        vec![game_root.join("steam_settings").join("configs.user.ini")]
    );
}

#[test]
fn test_resolve_staged_targets_prefers_subdir_binary_anchor_over_outer_nfo_leftover() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path();
    let gtaiv = game_root.join("GTAIV");
    fs::create_dir_all(&gtaiv).unwrap();
    fs::create_dir_all(game_root.join("Redistributables")).unwrap();
    fs::write(gtaiv.join("GTAIV.exe"), b"MZ").unwrap();
    // Stale non-binary file left in the outer installdir from an older apply.
    fs::write(game_root.join("rzr-grandtheftauto4v12059.nfo"), b"nfo").unwrap();

    let staged = vec![
        PathBuf::from("files/1911.dll"),
        PathBuf::from("files/GTAIV.exe"),
        PathBuf::from("rzr-grandtheftauto4v12059.nfo"),
    ];

    let resolved = resolve_staged_targets(&staged, game_root);
    assert_eq!(resolved.entries[0].targets, vec![gtaiv.join("1911.dll")]);
    assert_eq!(resolved.entries[1].targets, vec![gtaiv.join("GTAIV.exe")]);
}

#[test]
fn test_resolve_staged_targets_data_only_crack_prefers_higher_coverage() {
    let temp_dir = tempfile_tempdir();
    let game_root = temp_dir.path();
    fs::write(game_root.join("config.ini"), b"orig").unwrap();
    fs::write(game_root.join("a.json"), b"orig").unwrap();

    let staged = vec![
        PathBuf::from("files/config.ini"),
        PathBuf::from("files/data/a.json"),
        PathBuf::from("files/data/b.json"),
    ];

    let resolved = resolve_staged_targets(&staged, game_root);
    let targets_by_rel: std::collections::HashMap<PathBuf, Vec<PathBuf>> = resolved
        .entries
        .into_iter()
        .map(|entry| (entry.archive_rel, entry.targets))
        .collect();

    assert_eq!(
        targets_by_rel[&PathBuf::from("files/config.ini")],
        vec![game_root.join("config.ini")]
    );
    assert_eq!(
        targets_by_rel[&PathBuf::from("files/data/a.json")],
        vec![game_root.join("data").join("a.json")]
    );
    assert_eq!(
        targets_by_rel[&PathBuf::from("files/data/b.json")],
        vec![game_root.join("data").join("b.json")]
    );
}

/// Fallback helper for direct tests with no extra dependencies.
struct TempDirGuard(std::path::PathBuf);
impl TempDirGuard {
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tempfile_tempdir() -> TempDirGuard {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!(
        "aetherdesk_crack_locate_test_{}_{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    TempDirGuard(path)
}
