// Locating where each extracted crack file should land in the game.
//
// Crack archives are inconsistent: some place files directly at the game root,
// others nest them under wrapper folders (such as `files/` or `Release/Crack/`)
// and introduce brand-new subdirectories of their own (such as `RUNE/`,
// `RUNE/cache/avatars/`, or `steam_settings/`).
//
// For a full staged batch (`resolve_staged_targets`), we anchor the wrapper
// prefix against the game's existing files and folders once before any write:
//   * flat cracks (every file at the staging root) replace every matching
//     filename anywhere under the game installdir, falling back to the real
//     game root (`game_content_root`),
//   * hierarchical cracks find the best wrapper prefix whose stripped paths
//     match existing files (strongest) or existing directory chains in
//     `game_content_root`; every file under that prefix keeps its full relative
//     tree, including new crack subdirectories, while stray files outside the
//     prefix (e.g. a sibling `.nfo`) fall back to `resolve_file_target`,
//   * purely additive hierarchical cracks with no existing anchors preserve
//     their archive-relative layout directly under `game_content_root`.
//
// "The game root" here is the folder the game actually lives in. Steam's
// `installdir` is often a wrapper (`common/<name>/<name>/game.exe`): the
// installdir folder then holds nothing but the real game folder. A crack file
// the game does not already have belongs next to the game, not next to that
// wrapper, so `game_content_root` resolves the base once per call: it descends
// while the installdir looks like a wrapper, that is while it holds a single
// folder, no executable of its own, and either no other entry at all or a
// folder named like the installdir (or holding its executable).
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// How `resolve_staged_targets` mapped a staged crack batch onto the game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolutionStrategy {
    /// Every staged file sat at the staging root; files were matched by name
    /// across the game tree.
    Flat,
    /// A wrapper prefix inside staging anchored against existing game files or
    /// directories under `target_base`; files under `prefix` keep their
    /// relative subdirectories beneath `target_base`.
    AnchoredPrefix {
        prefix: PathBuf,
        target_base: PathBuf,
        binary_matches: usize,
        file_matches: usize,
        dir_matches: usize,
        covered_files: usize,
    },
    /// Hierarchical archive with no existing file or directory anchors in the
    /// game; relative paths are preserved under `content_root`.
    DirectRelative,
}

impl fmt::Display for ResolutionStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flat => write!(f, "flat"),
            Self::AnchoredPrefix {
                prefix,
                target_base,
                binary_matches,
                file_matches,
                dir_matches,
                covered_files,
            } => {
                let label = if prefix.as_os_str().is_empty() {
                    "<archive root>".to_string()
                } else {
                    prefix.display().to_string()
                };
                write!(
                    f,
                    "anchored prefix '{label}' -> '{}' (binary_matches={binary_matches}, file_matches={file_matches}, dir_matches={dir_matches}, covered={covered_files})",
                    target_base.display()
                )
            }
            Self::DirectRelative => write!(f, "direct relative (no existing anchors)"),
        }
    }
}

/// Resolution result for one staged file in a batch.
#[derive(Debug, Clone)]
pub struct ResolvedStagedFile {
    pub archive_rel: PathBuf,
    pub targets: Vec<PathBuf>,
    /// True when the file was placed by the primary batch strategy (or under
    /// the winning anchor prefix), false when it fell back outside the anchor.
    pub within_anchor: bool,
}

/// Full pre-mutation target plan for one staged crack source.
#[derive(Debug, Clone)]
pub struct StagedResolution {
    pub content_root: PathBuf,
    pub strategy: ResolutionStrategy,
    pub entries: Vec<ResolvedStagedFile>,
}

fn normal_components(path: &Path) -> Vec<OsString> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_os_string()),
            _ => None,
        })
        .collect()
}

/// Count how many leading directory components in `dirs` exist as consecutive
/// directories starting at `base_root`.
fn existing_leading_dir_depth(dirs: &[OsString], base_root: &Path) -> usize {
    let mut cursor = base_root.to_path_buf();
    let mut depth = 0usize;
    for part in dirs {
        cursor.push(part);
        if cursor.is_dir() {
            depth += 1;
        } else {
            break;
        }
    }
    depth
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct SuffixRank {
    is_file: bool,
    parent_is_dir: bool,
    dir_depth: usize,
    start: Reverse<usize>,
}

/// Determine the target location in `base_root` for a staged file whose path
/// relative to the archive root is `archive_rel`.
///
/// Matches the strongest existing anchor in `base_root` — an existing file, an
/// existing immediate parent directory, or the deepest existing leading
/// directory chain (so new subdirectories beneath an existing game folder are
/// preserved instead of flattened) — and falls back to `base_root.join(name)`
/// when no component matches.
pub fn resolve_file_target(archive_rel: &Path, base_root: &Path) -> PathBuf {
    let components = normal_components(archive_rel);

    if components.is_empty() {
        return base_root.to_path_buf();
    }

    let last = components.len() - 1;
    let mut best: Option<(SuffixRank, PathBuf)> = None;

    for start in 0..last {
        let suffix: PathBuf = components[start..].iter().collect();
        let candidate = base_root.join(&suffix);
        let is_file = candidate.is_file();
        let parent_is_dir = candidate.parent().is_some_and(Path::is_dir);
        let dir_depth = existing_leading_dir_depth(&components[start..last], base_root);

        if is_file || parent_is_dir || dir_depth > 0 {
            let rank = SuffixRank {
                is_file,
                parent_is_dir,
                dir_depth,
                start: Reverse(start),
            };
            if best.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
                best = Some((rank, candidate));
            }
        }
    }

    if let Some((_, candidate)) = best {
        return candidate;
    }

    base_root.join(&components[last])
}

fn is_binary_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "exe" | "dll" | "asi" | "ocx" | "sys"
            )
        })
}

fn count_covered_files(staged_rels: &[PathBuf], prefix: &Path) -> usize {
    staged_rels
        .iter()
        .filter(|rel| {
            let stripped = if prefix.as_os_str().is_empty() {
                Some(rel.as_path())
            } else {
                rel.strip_prefix(prefix).ok()
            };
            stripped.is_some_and(|rest| !rest.as_os_str().is_empty())
        })
        .count()
}

#[derive(Default)]
struct PrefixScore {
    binary_matches: usize,
    file_matches: usize,
    dir_matches: usize,
    dir_depth_sum: usize,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ContentAnchorRank {
    binary_matches: usize,
    binary_covered_files: usize,
    file_matches: usize,
    covered_files: usize,
    dir_matches: usize,
    dir_depth_sum: usize,
    prefix_len: Reverse<usize>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct SubdirAnchorRank {
    binary_matches: usize,
    binary_covered_files: usize,
    file_matches: usize,
    covered_files: usize,
    prefix_len: Reverse<usize>,
    base_depth: Reverse<usize>,
}

struct ChosenAnchor {
    prefix: PathBuf,
    target_base: PathBuf,
    binary_matches: usize,
    file_matches: usize,
    dir_matches: usize,
    covered_files: usize,
}

/// Resolve all staged files for one crack source against `game_root` in a
/// single pre-mutation pass.
pub fn resolve_staged_targets(staged_rels: &[PathBuf], game_root: &Path) -> StagedResolution {
    let content_root = game_content_root(game_root);
    let is_flat = staged_rels
        .iter()
        .all(|rel| normal_components(rel).len() == 1);

    if is_flat {
        let entries = staged_rels
            .iter()
            .map(|rel| ResolvedStagedFile {
                archive_rel: rel.clone(),
                targets: resolve_flat_targets(rel, game_root, &content_root),
                within_anchor: true,
            })
            .collect();
        return StagedResolution {
            content_root,
            strategy: ResolutionStrategy::Flat,
            entries,
        };
    }

    let mut scores: BTreeMap<PathBuf, PrefixScore> = BTreeMap::new();
    for rel in staged_rels {
        let components = normal_components(rel);
        if components.is_empty() {
            continue;
        }
        let last = components.len() - 1;
        for start in 0..components.len() {
            let prefix: PathBuf = components[..start].iter().collect();
            let suffix: PathBuf = components[start..].iter().collect();
            if content_root.join(&suffix).is_file() {
                let entry = scores.entry(prefix).or_default();
                entry.file_matches += 1;
                if is_binary_file(&suffix) {
                    entry.binary_matches += 1;
                }
            } else if start < last {
                let depth = existing_leading_dir_depth(&components[start..last], &content_root);
                if depth > 0 {
                    let entry = scores.entry(prefix).or_default();
                    entry.dir_matches += 1;
                    entry.dir_depth_sum += depth;
                }
            }
        }
    }

    let best_content_anchor = scores
        .into_iter()
        .filter(|(_, score)| score.file_matches > 0 || score.dir_matches > 0)
        .map(|(prefix, score)| {
            let covered_files = count_covered_files(staged_rels, &prefix);
            (prefix, score, covered_files)
        })
        .max_by_key(|(prefix, score, covered_files)| {
            let prefix_len = normal_components(prefix).len();
            ContentAnchorRank {
                binary_matches: score.binary_matches,
                binary_covered_files: if score.binary_matches > 0 {
                    *covered_files
                } else {
                    0
                },
                file_matches: score.file_matches,
                covered_files: *covered_files,
                dir_matches: score.dir_matches,
                dir_depth_sum: score.dir_depth_sum,
                prefix_len: Reverse(prefix_len),
            }
        });

    let chosen_anchor = match best_content_anchor {
        Some((prefix, score, covered_files)) if score.binary_matches > 0 => Some(ChosenAnchor {
            prefix,
            target_base: content_root.clone(),
            binary_matches: score.binary_matches,
            file_matches: score.file_matches,
            dir_matches: score.dir_matches,
            covered_files,
        }),
        other_anchor => {
            // When `content_root` has no binary file matches (for example
            // `Grand Theft Auto IV/` holding `GTAIV/` and `Redistributables/`,
            // possibly with stale `.nfo`/readme files at the outer root),
            // search subdirectories for a stronger file anchor.
            let subdir_anchor = find_subdir_file_anchor(staged_rels, game_root);
            match (other_anchor, subdir_anchor) {
                (Some((prefix, score, covered_files)), Some(subdir))
                    if score.file_matches > 0 && subdir.binary_matches == 0 =>
                {
                    Some(ChosenAnchor {
                        prefix,
                        target_base: content_root.clone(),
                        binary_matches: score.binary_matches,
                        file_matches: score.file_matches,
                        dir_matches: score.dir_matches,
                        covered_files,
                    })
                }
                (_, Some(subdir)) => Some(subdir),
                (Some((prefix, score, covered_files)), None) => Some(ChosenAnchor {
                    prefix,
                    target_base: content_root.clone(),
                    binary_matches: score.binary_matches,
                    file_matches: score.file_matches,
                    dir_matches: score.dir_matches,
                    covered_files,
                }),
                (None, None) => None,
            }
        }
    };

    if let Some(anchor) = chosen_anchor {
        let ChosenAnchor {
            prefix,
            target_base,
            binary_matches,
            file_matches,
            dir_matches,
            covered_files,
        } = anchor;
        let entries = staged_rels
            .iter()
            .map(|rel| {
                let stripped = if prefix.as_os_str().is_empty() {
                    Some(rel.as_path())
                } else {
                    rel.strip_prefix(&prefix).ok()
                };
                if let Some(rest) = stripped.filter(|p| !p.as_os_str().is_empty()) {
                    ResolvedStagedFile {
                        archive_rel: rel.clone(),
                        targets: vec![target_base.join(rest)],
                        within_anchor: true,
                    }
                } else {
                    ResolvedStagedFile {
                        archive_rel: rel.clone(),
                        targets: vec![resolve_file_target(rel, &target_base)],
                        within_anchor: false,
                    }
                }
            })
            .collect();
        return StagedResolution {
            content_root,
            strategy: ResolutionStrategy::AnchoredPrefix {
                prefix,
                target_base,
                binary_matches,
                file_matches,
                dir_matches,
                covered_files,
            },
            entries,
        };
    }

    let entries = staged_rels
        .iter()
        .map(|rel| ResolvedStagedFile {
            archive_rel: rel.clone(),
            targets: vec![content_root.join(rel)],
            within_anchor: true,
        })
        .collect();
    StagedResolution {
        content_root,
        strategy: ResolutionStrategy::DirectRelative,
        entries,
    }
}

fn filename_key(name: &OsStr) -> String {
    let text = name.to_string_lossy();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text.into_owned()
    }
}

/// Index every existing regular file under `dir` whose filename appears in
/// `wanted`, without following symlinks or junctions.
fn index_matching_files(
    dir: &Path,
    wanted: &HashSet<String>,
    index: &mut HashMap<String, Vec<PathBuf>>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            index_matching_files(&path, wanted, index);
        } else if kind.is_file() {
            if let Some(name) = path.file_name() {
                let key = filename_key(name);
                if wanted.contains(&key) {
                    index.entry(key).or_default().push(path);
                }
            }
        }
    }
}

/// Search `game_root` subdirectories for `(prefix, target_base)` pairs where
/// stripping `prefix` from staged files matches existing game files beneath
/// `target_base`.
fn find_subdir_file_anchor(staged_rels: &[PathBuf], game_root: &Path) -> Option<ChosenAnchor> {
    let mut wanted: HashSet<String> = HashSet::new();
    for rel in staged_rels {
        if let Some(name) = rel.file_name() {
            wanted.insert(filename_key(name));
        }
    }
    if wanted.is_empty() {
        return None;
    }

    let mut index: HashMap<String, Vec<PathBuf>> = HashMap::new();
    index_matching_files(game_root, &wanted, &mut index);
    if index.is_empty() {
        return None;
    }

    let mut scores: BTreeMap<(PathBuf, PathBuf), (usize, usize)> = BTreeMap::new();
    for rel in staged_rels {
        let components = normal_components(rel);
        let Some(file_name) = components.last() else {
            continue;
        };
        let Some(matched_paths) = index.get(&filename_key(file_name)) else {
            continue;
        };
        let is_binary = is_binary_file(rel);
        for matched_path in matched_paths {
            for start in 0..components.len() {
                let suffix_len = components.len() - start;
                let mut base = matched_path.as_path();
                let mut valid = true;
                for _ in 0..suffix_len {
                    match base.parent() {
                        Some(parent) => base = parent,
                        None => {
                            valid = false;
                            break;
                        }
                    }
                }
                if !valid || !base.starts_with(game_root) {
                    continue;
                }
                let suffix: PathBuf = components[start..].iter().collect();
                if base.join(&suffix).is_file() {
                    let prefix: PathBuf = components[..start].iter().collect();
                    let entry = scores.entry((prefix, base.to_path_buf())).or_default();
                    entry.0 += 1;
                    if is_binary {
                        entry.1 += 1;
                    }
                }
            }
        }
    }

    scores
        .into_iter()
        .map(|((prefix, target_base), (file_matches, binary_matches))| {
            let covered_files = count_covered_files(staged_rels, &prefix);
            (
                prefix,
                target_base,
                file_matches,
                binary_matches,
                covered_files,
            )
        })
        .max_by_key(
            |(prefix, target_base, file_matches, binary_matches, covered_files)| {
                let prefix_len = normal_components(prefix).len();
                let base_depth = target_base
                    .strip_prefix(game_root)
                    .map(|rel| normal_components(rel).len())
                    .unwrap_or(usize::MAX);
                SubdirAnchorRank {
                    binary_matches: *binary_matches,
                    binary_covered_files: if *binary_matches > 0 {
                        *covered_files
                    } else {
                        0
                    },
                    file_matches: *file_matches,
                    covered_files: *covered_files,
                    prefix_len: Reverse(prefix_len),
                    base_depth: Reverse(base_depth),
                }
            },
        )
        .map(
            |(prefix, target_base, file_matches, binary_matches, covered_files)| ChosenAnchor {
                prefix,
                target_base,
                binary_matches,
                file_matches,
                dir_matches: 0,
                covered_files,
            },
        )
}

fn resolve_flat_targets(archive_rel: &Path, game_root: &Path, content_root: &Path) -> Vec<PathBuf> {
    if let Some(file_name) = archive_rel.file_name() {
        let mut matches = Vec::new();
        find_matching_files(game_root, file_name, &mut matches);
        if !matches.is_empty() {
            matches.sort();
            matches.dedup();
            return matches;
        }
    }
    vec![resolve_file_target(archive_rel, content_root)]
}

/// The folder the game's files actually live in.
///
/// Steam's `installdir` is often a wrapper: `common/<name>/<name>/game.exe`
/// holds nothing but the folder with the real game (exe, `<name>_Data`, DLLs).
/// A crack file the game does not already have must land next to the game, not
/// next to that wrapper.
///
/// The descent follows a folder only while the installdir does not look like the
/// game itself (no executable at its level) and the folder does:
///
///   * it is the installdir's only entry (a pure wrapper, whatever its name), or
///   * it is the installdir's only folder and is named like the installdir (the
///     double-folder packaging convention) or holds an executable named like the
///     installdir.
///
/// Anything else - several folders, no folder, an executable at the installdir
/// level, or a folder carrying none of those signals - keeps the installdir as
/// the base. That also makes the change invisible for every game that is not
/// wrapper-packaged: the base is then the same path.
///
/// The residual gap is a stray file (a repack note, or a crack file left by an
/// earlier apply) next to a folder with no signal at all. That shape
/// keeps the base at the installdir; the recovery is removing the previous crack
/// (the "remove applied crack" flow, or answering "choose a new crack" in the
/// saved-crack prompt) and applying again.
fn game_content_root(installdir: &Path) -> PathBuf {
    let expected_name = installdir
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    let mut current = installdir.to_path_buf();
    loop {
        let Ok(entries) = std::fs::read_dir(&current) else {
            return current;
        };
        let mut entries_seen = 0usize;
        let mut folders: Vec<PathBuf> = Vec::new();
        let mut holds_own_executable = false;
        for entry in entries.flatten() {
            entries_seen += 1;
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                folders.push(entry.path());
            } else if is_executable(&entry.path()) {
                holds_own_executable = true;
            }
        }

        // A pure wrapper: nothing but one folder, whatever it is called.
        if entries_seen == 1 && folders.len() == 1 {
            if let Some(folder) = folders.pop() {
                current = folder;
                continue;
            }
        }

        // The only folder, next to files the game does not own: it is the game
        // root when it carries one of the two signals. A symlink or junction
        // never reaches here: `file_type` does not follow reparse points, so it
        // is neither a folder nor an executable and the descent stops - which is
        // the intended outcome, because the canonicalized target could leave the
        // game root and break every recorded path.
        if !holds_own_executable && folders.len() == 1 {
            if let Some(folder) = folders.pop() {
                let named_like_game = folder
                    .file_name()
                    .and_then(OsStr::to_str)
                    .map(|name| name.eq_ignore_ascii_case(expected_name))
                    .unwrap_or(false);
                if !expected_name.is_empty()
                    && (named_like_game || holds_executable_named(&folder, expected_name))
                {
                    current = folder;
                    continue;
                }
            }
        }

        return current;
    }
}

fn is_executable(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .map(|extension| extension.eq_ignore_ascii_case("exe"))
        .unwrap_or(false)
}

/// True when `folder` directly holds an executable file whose stem is
/// `expected_name` (case-insensitive). Links count as neither: `file_type` does
/// not follow reparse points.
fn holds_executable_named(folder: &Path, expected_name: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return false;
    };
    entries.flatten().any(|entry| {
        if !entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            return false;
        }
        let path = entry.path();
        is_executable(&path)
            && path
                .file_stem()
                .and_then(OsStr::to_str)
                .map(|stem| stem.eq_ignore_ascii_case(expected_name))
                .unwrap_or(false)
    })
}

/// Determine all target locations for a staged file whose path relative to the
/// archive root is `archive_rel`, inside the game rooted at `game_root` (Steam's
/// `installdir` folder).
///
/// When `is_flat_crack` is true (meaning every file in the crack source is a plain
/// normal file without any folder structure, e.g. `steam_api64.dll`), `game_root`
/// is searched recursively for any existing files whose name matches
/// `archive_rel.file_name()`.
///   - If matching files are found in any subdirectory of `game_root`, all their
///     paths are returned so every matching file in the game is replaced.
///   - If no matching files exist in `game_root`, the file falls back to the
///     game's real root (`game_content_root`).
///
/// When `is_flat_crack` is false (the crack archive contains folder structure),
/// it returns `[resolve_file_target(archive_rel, game_content_root)]`.
#[cfg(test)]
pub fn resolve_file_targets(
    archive_rel: &Path,
    game_root: &Path,
    is_flat_crack: bool,
) -> Vec<PathBuf> {
    // Files the game already has are replaced where they are (the search below
    // descends into wrapper folders too); files it does not have yet belong in
    // the folder that holds the game itself.
    let content_root = game_content_root(game_root);

    if is_flat_crack {
        return resolve_flat_targets(archive_rel, game_root, &content_root);
    }

    vec![resolve_file_target(archive_rel, &content_root)]
}

/// Recursively finds every existing file named `file_name` under `dir`.
///
/// Delegates the name comparison to the filesystem (`dir.join(name).is_file()`)
/// instead of folding names in Rust: Windows matches case-insensitively with
/// Unicode (not ASCII) rules, so a file differing only by the case of a
/// non-ASCII letter — which ASCII folding missed — is now found.
fn find_matching_files(dir: &Path, file_name: &OsStr, matches: &mut Vec<PathBuf>) {
    let candidate = dir.join(file_name);
    if candidate.is_file() {
        matches.push(candidate);
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            find_matching_files(&entry.path(), file_name, matches);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn flat_crack_without_a_match_falls_back_to_the_content_root() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("game");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("game.exe"), b"MZ").unwrap();

        let targets = resolve_file_targets(Path::new("newfile.dll"), &game, true);

        assert_eq!(targets, vec![game.join("newfile.dll")]);
    }

    #[cfg(windows)]
    #[test]
    fn flat_crack_replaces_an_existing_file_that_differs_only_by_non_ascii_case() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("game");
        fs::create_dir_all(game.join("Binaries")).unwrap();
        fs::write(game.join("game.exe"), b"MZ").unwrap();
        fs::write(game.join("Binaries/Файл.dll"), b"original").unwrap();

        // Windows treats these two names as the same file: the flat crack must
        // replace the existing one instead of dropping a copy at the root.
        let targets = resolve_file_targets(Path::new("файл.dll"), &game, true);

        assert_eq!(
            targets,
            vec![game.join("Binaries/файл.dll")],
            "the existing file must be matched case-insensitively"
        );
    }

    #[test]
    fn structured_crack_still_resolves_into_existing_folders() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("game");
        fs::create_dir_all(game.join("Binaries")).unwrap();
        fs::write(game.join("game.exe"), b"MZ").unwrap();

        let targets = resolve_file_targets(Path::new("Binaries/extra.dll"), &game, false);

        assert_eq!(targets, vec![game.join("Binaries/extra.dll")]);
    }
}
