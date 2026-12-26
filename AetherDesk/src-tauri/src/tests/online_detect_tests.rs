//! Tests for the UCOnline2 detection engine (`online::detect`).
//!
//! Fixtures are fake folder trees built on `tempdir`: no real games, no Steam
//! or Tauri dependency.
//!
//! NOTE: this file is shared between the repo (included from `tests/mod.rs`) and
//! the standalone verification harness (`uco2_engine_harness`, included via
//! `#[path]`): do not change import paths without updating both.

use crate::online::detect::{DetectionError, GameInspector};
use crate::online::types::{Conflict, Engine, GameArch, PhotonFlavor};
use std::fs;
use std::path::{Component, Path};

fn write(dir: &Path, rel: &str, bytes: &[u8]) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// True when the trailing components of `path` are exactly `comps`
/// (cross-platform: no string comparisons with `/` or `\`).
fn ends_with_components(path: &Path, comps: &[&str]) -> bool {
    let actual: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let start = actual.len().saturating_sub(comps.len());
    actual.len() >= comps.len()
        && actual[start..]
            .iter()
            .zip(comps)
            .all(|(a, b)| a.as_str() == *b)
}

/// A mini Mono Unity game: `<Game>.exe` + `<Game>_Data/Managed/…`.
fn unity_mono_fixture(root: &Path) {
    write(root, "MyGame.exe", b"MZfakeexe");
    write(root, "MyGame_Data/Managed/Assembly-CSharp.dll", b"assembly");
    write(root, "MyGame_Data/Plugins/x86_64/steam_api64.dll", b"dll");
}

#[test]
fn unity_game_is_detected() {
    let tmp = tempfile::tempdir().unwrap();
    unity_mono_fixture(tmp.path());

    let report = GameInspector::inspect(tmp.path()).expect("Unity game must be detected");
    assert_eq!(report.engine, Engine::Unity);
    assert_eq!(report.arch, GameArch::X64);
    assert_eq!(report.ini_dir, tmp.path());
    // The DLL already lives in <Data>\Plugins\x86_64\ → the authoritative spot.
    assert!(ends_with_components(
        &report.steam_api_dir.unwrap(),
        &["MyGame_Data", "Plugins", "x86_64"]
    ));
    assert_eq!(
        report
            .game_exe
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .as_deref(),
        Some("MyGame.exe")
    );
    assert!(ends_with_components(
        &report.unity_data_dir.unwrap(),
        &["MyGame_Data"]
    ));
}

#[test]
fn unity_crash_handler_is_never_picked_as_game_exe() {
    // REPO case: UnityCrashHandler64.exe is BIGGER than REPO.exe; the pick must
    // still fall on REPO.exe (game-name match + engine-helper exclusion).
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "REPO.exe", b"small real game");
    write(
        tmp.path(),
        "UnityCrashHandler64.exe",
        b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
    );
    write(
        tmp.path(),
        "REPO_Data/Managed/Assembly-CSharp.dll",
        b"assembly",
    );

    let report = GameInspector::inspect(tmp.path()).expect("Unity game must be detected");
    assert_eq!(
        report
            .game_exe
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .as_deref(),
        Some("REPO.exe")
    );
}

#[test]
fn unity_game_exe_inside_subfolder_is_found() {
    // Machine Party case: the game folder sits one level under the root
    // (`<Game>_Windows\\`) and the exe is next to `<Game>_Data`.
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "Machine Party_Windows/Machine Party.exe",
        b"MZreal",
    );
    write(
        tmp.path(),
        "Machine Party_Windows/Machine Party_Data/Managed/a.dll",
        b"a",
    );
    write(
        tmp.path(),
        "Machine Party_Windows/Machine Party_Data/Plugins/x86_64/steam_api64.dll",
        b"dll",
    );

    let report = GameInspector::inspect(tmp.path()).expect("Unity game must be detected");
    assert_eq!(report.engine, Engine::Unity);
    assert_eq!(
        report
            .game_exe
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .as_deref(),
        Some("Machine Party.exe")
    );
}

#[test]
fn generic_game_with_only_32bit_steam_api_is_detected() {
    // SpeedRunners and the like: only a 32-bit steam_api.dll, no _Data and no
    // Shipping exe; detection must not require them.
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "SpeedRunners.exe", b"MZ");
    write(tmp.path(), "steam_api.dll", b"dll32");

    let report = GameInspector::inspect(tmp.path()).expect("generic 32-bit game must be detected");
    assert_eq!(report.engine, Engine::Generic);
    assert_eq!(report.arch, GameArch::X86);
    assert_eq!(report.steam_api_dir.as_deref(), Some(tmp.path()));
    assert_eq!(
        report
            .game_exe
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .as_deref(),
        Some("SpeedRunners.exe")
    );
}

#[test]
fn unity_without_marker_is_not_unity() {
    // Farming Simulator's `web_data`: *_Data with neither Managed nor il2cpp.
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Game/web_data/whatever.bin", b"x");
    write(tmp.path(), "Game/Game.exe", b"MZ");
    write(tmp.path(), "Game/steam_api64.dll", b"dll");

    let report = GameInspector::inspect(tmp.path()).expect("must fall back to Generic");
    assert_eq!(report.engine, Engine::Generic);
}

#[test]
fn unity_without_any_dll_uses_plugins_convention() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "MyGame.exe", b"MZ");
    write(tmp.path(), "MyGame_Data/Managed/Assembly-CSharp.dll", b"a");

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.engine, Engine::Unity);
    // Fallback convention: <Data>\Plugins\x86_64\
    assert!(ends_with_components(
        &report.steam_api_dir.unwrap(),
        &["MyGame_Data", "Plugins", "x86_64"]
    ));
}

#[test]
fn unreal_shipping_exe_found_and_crash_report_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "Engine/Binaries/Win64/MyGame-Win64-Shipping.exe",
        b"MZshipping",
    );
    // CrashReportClient must NOT win.
    write(
        tmp.path(),
        "Engine/Binaries/Win64/CrashReportClient-Win64-Shipping.exe",
        b"MZcrash",
    );
    // Typical DLL spot for Unreal.
    write(
        tmp.path(),
        "Engine/Binaries/ThirdParty/Steamworks/Steamv153/Win64/steam_api64.dll",
        b"dll",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.engine, Engine::Unreal);
    assert!(ends_with_components(
        &report.game_exe.unwrap(),
        &["Engine", "Binaries", "Win64", "MyGame-Win64-Shipping.exe"]
    ));
    // ini goes next to the running exe, NOT in the root!
    assert!(ends_with_components(
        &report.ini_dir,
        &["Engine", "Binaries", "Win64"]
    ));
    assert!(ends_with_components(
        &report.steam_api_dir.unwrap(),
        &["ThirdParty", "Steamworks", "Steamv153", "Win64"]
    ));
}

#[test]
fn duplicate_steam_api64_picks_dir_next_to_biggest_exe() {
    let tmp = tempfile::tempdir().unwrap();
    // Copy in root next to a small launcher...
    write(tmp.path(), "MyGame.exe", b"MZsmalllauncher");
    write(tmp.path(), "steam_api64.dll", b"root-copy");
    // ...and copy in x64\ next to the real (bigger) binary.
    write(
        tmp.path(),
        "x64/MyGame.exe",
        b"MZthis-is-the-big-real-game-binary",
    );
    write(tmp.path(), "x64/steam_api64.dll", b"real-copy");

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(ends_with_components(
        &report.steam_api_dir.unwrap(),
        &["x64"]
    ));
}

#[test]
fn nested_repack_unity_is_found_recursively() {
    // ColdClientLoader layout: loader in root, real game nested.
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Vampire Survivors.exe", b"MZloader");
    write(
        tmp.path(),
        "Vampire Survivors/VampireSurvivors.exe",
        b"MZgame",
    );
    write(
        tmp.path(),
        "Vampire Survivors/VampireSurvivors_Data/Managed/Assembly-CSharp.dll",
        b"a",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.engine, Engine::Unity);
    // ini_dir = parent of the *_Data (the nested game's dir).
    assert!(ends_with_components(
        &report.ini_dir,
        &["Vampire Survivors"]
    ));
}

#[test]
fn x86_game_is_detected() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "OldGame.exe", b"MZ");
    write(tmp.path(), "OldGame_Data/Managed/Assembly-CSharp.dll", b"a");
    write(
        tmp.path(),
        "OldGame_Data/Plugins/x86/steam_api.dll",
        b"dll32",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.arch, GameArch::X86);
    assert!(ends_with_components(
        &report.steam_api_dir.unwrap(),
        &["OldGame_Data", "Plugins", "x86"]
    ));
    // The DLL to install for this game is the x86 one.
    assert_eq!(report.arch.steam_api_file_name(), "steam_api.dll");
}

#[test]
fn mono_backends_photon_voice_playfab() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "MyGame.exe", b"MZ");
    write(tmp.path(), "MyGame_Data/Managed/Assembly-CSharp.dll", b"a");
    write(
        tmp.path(),
        "MyGame_Data/Managed/PhotonRealtime.dll",
        b"photon",
    );
    write(tmp.path(), "MyGame_Data/Managed/PhotonVoice.dll", b"voice");
    write(
        tmp.path(),
        "MyGame_Data/Managed/PlayFabAllSDK.dll",
        b"playfab",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.backends.photon, PhotonFlavor::Realtime);
    assert!(report.backends.photon_voice);
    assert!(report.backends.playfab);
    assert!(!report.backends.eos);
    assert!(!report.backends.coherence);
}

#[test]
fn mono_fusion_flavor() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "MyGame.exe", b"MZ");
    write(
        tmp.path(),
        "MyGame_Data/Managed/Fusion.Realtime.dll",
        b"fusion",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.backends.photon, PhotonFlavor::Fusion);
}

#[test]
fn il2cpp_backends_from_metadata_strings() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "MyGame.exe", b"MZ");
    write(
        tmp.path(),
        "MyGame_Data/il2cpp_data/Metadata/global-metadata.dat",
        b"garbage LoadBalancingClient garbage PlayFabSettings CoherenceBridge",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.backends.photon, PhotonFlavor::Realtime);
    assert!(report.backends.playfab);
    assert!(report.backends.coherence);
}

#[test]
fn unreal_eos_from_exe_and_sdk_dll() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "Engine/Binaries/Win64/MyGame-Win64-Shipping.exe",
        b"header OnlineSubsystemEOS footer",
    );
    write(
        tmp.path(),
        "Engine/Binaries/Win64/EOSSDK-Win64-Shipping.dll",
        b"eos sdk",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.engine, Engine::Unreal);
    assert!(report.backends.eos);
}

#[test]
fn coherence_schema_file_is_a_marker() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "MyGame.exe", b"MZ");
    write(tmp.path(), "MyGame_Data/Managed/Assembly-CSharp.dll", b"a");
    write(
        tmp.path(),
        "MyGame_Data/StreamingAssets/combined.schema",
        b"{}",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(report.backends.coherence);
}

#[test]
fn conflicts_are_detected() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Game.exe", b"MZ");
    write(tmp.path(), "steamclient64.ini", b"[settings]");
    write(tmp.path(), "steam_api64.dll", b"dll");
    write(tmp.path(), "SteamFix64.dll", b"fix");
    write(tmp.path(), "winmm.dll", b"tiny-proxy");
    // Big proxy → NOT a conflict (legitimate game file).
    let big = vec![0u8; 500_000];
    write(tmp.path(), "dxgi.dll", &big);

    let report = GameInspector::inspect(tmp.path()).unwrap();
    let kinds: Vec<String> = report
        .conflicts
        .iter()
        .map(|c| match c {
            Conflict::ColdClientLoader(_) => "coldclient".to_string(),
            Conflict::SteamFix(_) => "steamfix".to_string(),
            Conflict::Ofme(_) => "ofme".to_string(),
            Conflict::NamedFixFile(_) => "named".to_string(),
            Conflict::ProxyDll(_) => "proxy".to_string(),
        })
        .collect();
    assert!(kinds.contains(&"coldclient".to_string()));
    assert!(kinds.contains(&"steamfix".to_string()));
    assert!(kinds.contains(&"named".to_string()));
    assert!(
        !kinds.contains(&"proxy".to_string()),
        "big dxgi.dll must not be a proxy conflict"
    );
}

#[test]
fn steamless_markers_are_detected() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Game.exe", b"MZ");
    write(tmp.path(), "steam_api64.dll", b"dll");
    write(tmp.path(), "Game.exe.steamstub.bak", b"orig");

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(report.steamless_applied);
}

#[test]
fn unrecognized_game_returns_error() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "readme.txt", b"not a game");

    let err = GameInspector::inspect(tmp.path()).unwrap_err();
    assert!(matches!(err, DetectionError::UnrecognizedGame(_)));
}

#[test]
fn x86_game_has_warning() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "OldGame.exe", b"MZ");
    write(tmp.path(), "OldGame_Data/Managed/Assembly-CSharp.dll", b"a");
    write(
        tmp.path(),
        "OldGame_Data/Plugins/x86/steam_api.dll",
        b"dll32",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(report
        .warnings
        .iter()
        .any(|w| w.contains("32-bit") || w.contains("32 bit")));
}

#[test]
fn nested_ofme_pack_is_a_conflict_even_away_from_steam_api() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "Engine/Binaries/Win64/MyGame-Win64-Shipping.exe",
        b"MZshipping",
    );
    write(
        tmp.path(),
        "Engine/Binaries/ThirdParty/Steamworks/Steamv153/Win64/steam_api64.dll",
        b"dll",
    );
    write(tmp.path(), "Engine/Binaries/Win64/OnlineFix64.dll", b"ofme");

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(
        report
            .conflicts
            .iter()
            .any(|c| matches!(c, Conflict::Ofme(_))),
        "OFME next to the Shipping exe must be a conflict"
    );
}

#[test]
fn overlay_target_names_are_not_conflicts() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Game.exe", b"MZ");
    write(tmp.path(), "steam_api64.dll", b"dll");
    write(tmp.path(), "version.dll", b"tiny-overlay-or-proxy");
    write(tmp.path(), "XINPUT1_3.dll", b"tiny-xinput");

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(
        !report
            .conflicts
            .iter()
            .any(|c| matches!(c, Conflict::ProxyDll(_))),
        "version.dll / XINPUT1_3.dll belong to the overlay proxy, not conflict quarantine"
    );
}

#[test]
fn named_winmm_skips_generic_proxy_conflicts() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Game.exe", b"MZ");
    write(tmp.path(), "steam_api64.dll", b"dll");
    write(tmp.path(), "winmm.dll", b"tiny");
    write(tmp.path(), "dxgi.dll", b"tiny-dxgi");

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(report
        .conflicts
        .iter()
        .any(|c| matches!(c, Conflict::NamedFixFile(_))));
    assert!(
        !report
            .conflicts
            .iter()
            .any(|c| matches!(c, Conflict::ProxyDll(_))),
        "generic proxies stay put when a named winmm loader identifies the chain"
    );
}

#[test]
fn overlay_target_skipped_for_phasmophobia() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Phasmophobia.exe", b"MZ");
    write(
        tmp.path(),
        "Phasmophobia_Data/Managed/Assembly-CSharp.dll",
        b"a",
    );
    write(
        tmp.path(),
        "Phasmophobia_Data/Plugins/x86_64/steam_api64.dll",
        b"dll",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    let err = crate::online::detect::overlay_target(&report).unwrap_err();
    assert!(err.contains("Phasmophobia"));
}

/// Builds a minimal valid PE32+ (64-bit) image whose single `.rdata` section
/// contains an import directory listing `dll_names`.
fn minimal_pe64_with_imports(dll_names: &[&str]) -> Vec<u8> {
    // Layout:
    // 0x000..0x040: DOS header (e_lfanew = 0x80)
    // 0x080..0x188: PE signature (4) + COFF header (20) + Optional header PE32+ (240)
    // 0x188..0x1B0: 1 section header (40 bytes): VA = 0x1000, RawOffset = 0x200, Size = 0x400
    // 0x200..0x600: .rdata: import descriptors at RVA 0x1000, ASCII names at RVA 0x1100+
    let mut buf = vec![0u8; 0x600];
    buf[0] = b'M';
    buf[1] = b'Z';
    buf[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());

    let pe = 0x80;
    buf[pe..pe + 4].copy_from_slice(&0x0000_4550u32.to_le_bytes()); // "PE\0\0"
    buf[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections = 1
    buf[pe + 20..pe + 22].copy_from_slice(&240u16.to_le_bytes()); // SizeOfOptionalHeader = 240

    let opt = pe + 24;
    buf[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+
    let data_dirs = opt + 112;
    buf[data_dirs + 8..data_dirs + 12].copy_from_slice(&0x1000u32.to_le_bytes()); // Import RVA
    buf[data_dirs + 12..data_dirs + 16].copy_from_slice(&0x100u32.to_le_bytes()); // Import Size

    let sec = opt + 240;
    buf[sec..sec + 6].copy_from_slice(b".rdata");
    buf[sec + 8..sec + 12].copy_from_slice(&0x400u32.to_le_bytes()); // VirtualSize
    buf[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes()); // VirtualAddress
    buf[sec + 16..sec + 20].copy_from_slice(&0x400u32.to_le_bytes()); // SizeOfRawData
    buf[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes()); // PointerToRawData

    let mut desc_off = 0x200;
    let mut name_off = 0x300;
    for dll in dll_names {
        let name_rva = 0x1000u32 + u32::try_from(name_off - 0x200).unwrap();
        buf[desc_off + 12..desc_off + 16].copy_from_slice(&name_rva.to_le_bytes());
        buf[name_off..name_off + dll.len()].copy_from_slice(dll.as_bytes());
        buf[name_off + dll.len()] = 0;
        desc_off += 20;
        name_off += dll.len() + 1;
    }
    buf
}

#[test]
fn unreal_overlay_target_is_winmm_dll() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "Game/Binaries/Win64/Game-Win64-Shipping.exe",
        b"MZshipping",
    );
    write(
        tmp.path(),
        "Engine/Binaries/ThirdParty/Steamworks/Win64/steam_api64.dll",
        b"dll",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    let target = crate::online::detect::overlay_target(&report).expect("Unreal overlay target");
    assert_eq!(target.file_name, "winmm.dll");
    assert!(ends_with_components(
        &target.path,
        &["Game", "Binaries", "Win64", "winmm.dll"]
    ));
}

#[test]
fn generic_overlay_target_uses_pe_imports_with_version_fallback() {
    // Imports WINMM.dll -> picks winmm.dll.
    let tmp_winmm = tempfile::tempdir().unwrap();
    write(
        tmp_winmm.path(),
        "Game.exe",
        &minimal_pe64_with_imports(&["KERNEL32.dll", "WINMM.dll", "VERSION.dll"]),
    );
    write(tmp_winmm.path(), "steam_api64.dll", b"dll");
    let report = GameInspector::inspect(tmp_winmm.path()).unwrap();
    let target = crate::online::detect::overlay_target(&report).expect("generic winmm");
    assert_eq!(target.file_name, "winmm.dll");

    // Imports only version.dll -> picks version.dll.
    let tmp_ver = tempfile::tempdir().unwrap();
    write(
        tmp_ver.path(),
        "Game.exe",
        &minimal_pe64_with_imports(&["KERNEL32.dll", "version.dll"]),
    );
    write(tmp_ver.path(), "steam_api64.dll", b"dll");
    let report = GameInspector::inspect(tmp_ver.path()).unwrap();
    let target = crate::online::detect::overlay_target(&report).expect("generic version");
    assert_eq!(target.file_name, "version.dll");

    // Packed/non-PE exe -> falls back to version.dll (never errors).
    let tmp_packed = tempfile::tempdir().unwrap();
    write(tmp_packed.path(), "Game.exe", b"MZnot-a-real-pe");
    write(tmp_packed.path(), "steam_api64.dll", b"dll");
    let report = GameInspector::inspect(tmp_packed.path()).unwrap();
    let target = crate::online::detect::overlay_target(&report).expect("generic fallback");
    assert_eq!(target.file_name, "version.dll");
}

#[test]
fn uco2_owned_winmm_beside_union_crax_ini_is_not_a_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Game.exe", b"MZ");
    write(tmp.path(), "steam_api64.dll", b"uco2");
    write(tmp.path(), "union-crax.ini", b"[Settings]\nAppId=480\n");
    write(tmp.path(), "winmm.dll", b"uco2-overlay-proxy");

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(
        !report.conflicts.iter().any(|c| matches!(
            c,
            Conflict::NamedFixFile(p)
                if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("winmm.dll"))
        )),
        "UCO2's own winmm.dll next to union-crax.ini must not be flagged as a conflict: {:?}",
        report.conflicts
    );
}

#[test]
fn unreal_playfab_client_api_and_settings_markers_are_detected() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "Game/Binaries/Win64/Game-Win64-Shipping.exe",
        b"header PlayFabClientAPI footer",
    );
    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(report.backends.playfab);
}

#[test]
fn multi_copy_steam_api64_lists_all_copies_with_primary_first() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "MyGame.exe", b"MZthis-is-the-main-game");
    write(tmp.path(), "steam_api64.dll", b"root-copy");
    write(
        tmp.path(),
        "MyGame_Data/Managed/Assembly-CSharp.dll",
        b"asm",
    );
    write(
        tmp.path(),
        "MyGame_Data/Plugins/x86_64/steam_api64.dll",
        b"plugins-copy",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.steam_api_paths.len(), 2);
    assert_eq!(
        report.steam_api_paths[0],
        report
            .steam_api_dir
            .as_ref()
            .unwrap()
            .join("steam_api64.dll")
    );
    assert!(report.steam_api_paths.iter().any(|p| ends_with_components(
        p,
        &["MyGame_Data", "Plugins", "x86_64", "steam_api64.dll"]
    )));
    assert_eq!(report.overlay_proxy_name.as_deref(), Some("version.dll"));
}

#[test]
fn mono_photon_bolt_and_realtime_coexist_with_warnings() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "BoltGame.exe", b"MZ");
    write(tmp.path(), "BoltGame_Data/Managed/Photon.Bolt.dll", b"bolt");
    write(
        tmp.path(),
        "BoltGame_Data/Managed/PhotonRealtime.dll",
        b"realtime",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(report.backends.has_photon());
    assert!(report.backends.has_photon_bolt());
    assert!(report.backends.has_photon_realtime());
    assert!(!report.backends.has_photon_fusion());
    assert_eq!(report.backends.photon, PhotonFlavor::Bolt);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("Photon Bolt") && w.contains("KeepGameApp")),
        "expected Photon Bolt caveat warning, got {:?}",
        report.warnings
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("Realtime") && w.contains("KeepGameApp")),
        "expected shared KeepGameApp warning for Bolt+Realtime, got {:?}",
        report.warnings
    );
}

#[test]
fn il2cpp_photon_bolt_from_metadata_strings() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "BoltIl2cpp.exe", b"MZ");
    write(
        tmp.path(),
        "BoltIl2cpp_Data/il2cpp_data/Metadata/global-metadata.dat",
        b"header BoltRuntimeSettings trailer",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert!(report.backends.has_photon_bolt());
    assert_eq!(report.backends.photon, PhotonFlavor::Bolt);
}

#[test]
fn x64_game_collects_extra_x86_steam_api_copies() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "MyGame.exe", b"MZthis-is-the-main-game");
    write(tmp.path(), "MyGame_Data/Managed/Assembly-CSharp.dll", b"a");
    write(
        tmp.path(),
        "MyGame_Data/Plugins/x86_64/steam_api64.dll",
        b"dll64",
    );
    write(
        tmp.path(),
        "MyGame_Data/Plugins/x86/steam_api.dll",
        b"dll32-plugins",
    );
    write(tmp.path(), "Helper/steam_api.dll", b"dll32-helper");

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.arch, GameArch::X64);
    assert_eq!(report.steam_api_paths.len(), 1);
    assert_eq!(report.x86_steam_api_paths.len(), 2);
    assert!(report
        .x86_steam_api_paths
        .iter()
        .any(|p| { ends_with_components(p, &["MyGame_Data", "Plugins", "x86", "steam_api.dll"]) }));
    assert!(report
        .x86_steam_api_paths
        .iter()
        .any(|p| ends_with_components(p, &["Helper", "steam_api.dll"])));
}

#[test]
fn x86_game_leaves_x86_extra_steam_api_paths_empty() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "OldGame.exe", b"MZ");
    write(tmp.path(), "OldGame_Data/Managed/Assembly-CSharp.dll", b"a");
    write(
        tmp.path(),
        "OldGame_Data/Plugins/x86/steam_api.dll",
        b"dll32",
    );

    let report = GameInspector::inspect(tmp.path()).unwrap();
    assert_eq!(report.arch, GameArch::X86);
    assert_eq!(report.steam_api_paths.len(), 1);
    assert!(report.x86_steam_api_paths.is_empty());
}
