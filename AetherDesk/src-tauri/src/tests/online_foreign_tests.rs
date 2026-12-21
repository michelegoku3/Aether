use crate::online::foreign::{conflict_for_ofme_file, has_ofme, scan, ForeignOnlineReport};
use crate::online::types::Conflict;
use std::fs;
use std::path::{Path, PathBuf};

fn write(dir: &Path, rel: &str, bytes: &[u8]) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn onlinefix64_is_ofme() {
    let conflicts = vec![Conflict::Ofme(PathBuf::from("C:/game/OnlineFix64.dll"))];
    assert!(has_ofme(&conflicts));
    let report = ForeignOnlineReport::from_conflicts(&conflicts);
    assert!(report.ofme);
    assert!(report.refuse_uco2().contains("OnlineFix64.dll"));
}

#[test]
fn steamfix_is_ofme_family() {
    let conflicts = vec![Conflict::SteamFix(PathBuf::from("SteamFix64.dll"))];
    assert!(has_ofme(&conflicts));
}

#[test]
fn proxy_dll_alone_is_not_ofme() {
    let conflicts = vec![Conflict::ProxyDll(PathBuf::from("dxgi.dll"))];
    assert!(!has_ofme(&conflicts));
}

#[test]
fn winmm_without_sibling_is_not_ofme() {
    let conflicts = vec![Conflict::NamedFixFile(PathBuf::from(
        "/tmp/no-such-game/winmm.dll",
    ))];
    assert!(!has_ofme(&conflicts));
}

#[test]
fn dlllist_named_file_is_ofme() {
    let conflicts = vec![Conflict::NamedFixFile(PathBuf::from("dlllist.txt"))];
    assert!(has_ofme(&conflicts));
}

#[test]
fn nested_ofme_pack_next_to_shipping_exe_is_detected() {
    // Bodycam-style: steam_api in ThirdParty, OFME next to the Shipping exe.
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        "Engine/Binaries/Win64/Bodycam-Win64-Shipping.exe",
        b"MZ",
    );
    write(
        tmp.path(),
        "Engine/Binaries/ThirdParty/Steamworks/Win64/steam_api64.dll",
        b"dll",
    );
    write(tmp.path(), "Engine/Binaries/Win64/OnlineFix64.dll", b"ofme");
    write(tmp.path(), "Engine/Binaries/Win64/OnlineFix.ini", b"[fix]");

    let report = scan(tmp.path());
    assert!(report.ofme, "nested OnlineFix64.dll must be detected");
    assert!(!report.uco2);
    assert!(report
        .files
        .iter()
        .any(|p| p.file_name().and_then(|n| n.to_str()) == Some("OnlineFix64.dll")));
}

#[test]
fn nested_union_crax_is_uco2_not_ofme() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Game.exe", b"MZ");
    write(tmp.path(), "Binaries/Win64/union-crax.ini", b"[Settings]");
    write(tmp.path(), "Binaries/Win64/steam_api64.dll", b"dll");

    let report = scan(tmp.path());
    assert!(report.uco2);
    assert!(!report.ofme);
}

#[test]
fn overlay_proxy_dll_is_uco2() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "overlay_proxy.dll", b"proxy");

    let report = scan(tmp.path());
    assert!(report.uco2);
    assert!(!report.ofme);
}

#[test]
fn winmm_alone_on_disk_is_not_ofme() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "winmm.dll", b"audio");

    let report = scan(tmp.path());
    assert!(!report.ofme);
}

#[test]
fn uco2_marker_scan_preserves_every_file_including_original_plugins() {
    let tmp = tempfile::tempdir().unwrap();
    let files: [(&str, &[u8]); 7] = [
        ("Binaries/Win64/union-crax.ini", b"[Settings]"),
        ("Binaries/Win64/overlay_proxy.dll", b"proxy sentinel"),
        (
            "Binaries/Win64/plugins/Photon_Universal.dll",
            b"photon sentinel",
        ),
        (
            "Binaries/Win64/plugins/EOS_custom.dll",
            b"original EOS plugin",
        ),
        (
            "Binaries/Win64/plugins/coherence_universal.dll",
            b"coherence sentinel",
        ),
        ("Binaries/Win64/steam_api64.dll", b"original steam DLL"),
        ("Binaries/Win64/plugins/original.dll", b"original plugin"),
    ];
    for (relative, bytes) in files {
        write(tmp.path(), relative, bytes);
    }

    let report = scan(tmp.path());
    assert!(report.uco2);
    assert!(!report.ofme);
    assert!(
        report.files.is_empty(),
        "only OFME paths belong in this list"
    );
    for (relative, bytes) in files {
        assert_eq!(fs::read(tmp.path().join(relative)).unwrap(), bytes);
    }
}

#[test]
fn content_dir_is_not_scanned() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Content/OnlineFix64.dll", b" decoy ");
    write(tmp.path(), "Game.exe", b"MZ");

    let report = scan(tmp.path());
    assert!(!report.ofme, "asset folders must not produce OFME hits");
}

#[test]
fn variant_spellings_match_by_family_stem() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Game.exe", b"MZ");
    write(tmp.path(), "Binaries/Win64/My-OnlineFix-Pack.dll", b"ofme");
    write(tmp.path(), "Binaries/Win64/SteamFix_loader.dll", b"ofme");

    let report = scan(tmp.path());
    assert!(report.ofme, "stem variants must be detected");
    assert_eq!(report.files.len(), 2);
}

#[test]
fn lookalike_names_without_stems_are_not_ofme() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Game.exe", b"MZ");
    write(tmp.path(), "online.dll", b"legit");
    write(tmp.path(), "fixer.dll", b"legit");
    write(tmp.path(), "steam_api64.dll", b"legit");

    let report = scan(tmp.path());
    assert!(!report.ofme);
    assert!(report.files.is_empty());
}

#[test]
fn of_companion_pair_detected_when_ofme_pack_present() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "BigWalk.exe", b"MZ");
    write(tmp.path(), "OnlineFix64.dll", b"ofme");
    write(
        tmp.path(),
        "Big Walk_Data/Plugins/x86_64/CustomWrapper.of",
        b"of",
    );
    write(
        tmp.path(),
        "Big Walk_Data/Plugins/x86_64/CustomWrapper.dll",
        b"wrapper",
    );
    write(
        tmp.path(),
        "Big Walk_Data/Plugins/x86_64/LegitPlugin.dll",
        b"legit",
    );

    let report = scan(tmp.path());
    assert!(report.ofme);
    let names: Vec<_> = report
        .files
        .iter()
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
        .collect();
    assert!(names.contains(&"OnlineFix64.dll"), "got: {names:?}");
    assert!(names.contains(&"CustomWrapper.of"), "got: {names:?}");
    assert!(names.contains(&"CustomWrapper.dll"), "got: {names:?}");
    assert!(!names.contains(&"LegitPlugin.dll"), "got: {names:?}");
}

#[test]
fn known_eos_and_steam_of_wrappers_detected_without_root_markers() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "BigWalk.exe", b"MZ");
    write(
        tmp.path(),
        "Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.of",
        b"of",
    );
    write(
        tmp.path(),
        "Big Walk_Data/Plugins/x86_64/EOSSDK-Win64-Shipping.dll",
        b"wrapper",
    );

    let report = scan(tmp.path());
    assert!(
        report.ofme,
        "orphaned EOS .of wrapper pair must be detected"
    );
    let names: Vec<_> = report
        .files
        .iter()
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()))
        .collect();
    assert!(
        names.contains(&"EOSSDK-Win64-Shipping.of"),
        "got: {names:?}"
    );
    assert!(
        names.contains(&"EOSSDK-Win64-Shipping.dll"),
        "got: {names:?}"
    );

    let conflicts: Vec<_> = report
        .files
        .iter()
        .map(|p| conflict_for_ofme_file(p))
        .collect();
    assert!(
        has_ofme(&conflicts),
        "conflicts built from orphaned .of pair must classify as OFME"
    );
}

#[test]
fn unrelated_of_files_without_ofme_pack_are_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "Game.exe", b"MZ");
    write(tmp.path(), "data.of", b"data");
    write(tmp.path(), "Plugins/CustomThing.of", b"of");
    write(tmp.path(), "Plugins/CustomThing.dll", b"dll");

    let report = scan(tmp.path());
    assert!(!report.ofme);
    assert!(report.files.is_empty());
}
