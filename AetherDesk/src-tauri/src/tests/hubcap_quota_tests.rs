use std::time::{Duration, SystemTime};

use crate::providers::hubcap_generation::{
    current_est_day, release_quota_at, reserve_quota_at, GenerationKind,
    MAX_GAME_GENERATIONS_PER_DAY, MAX_WORKSHOP_GENERATIONS_PER_DAY,
};

/// Isolated quota file (and sibling lock) in a temp directory.
fn temp_quota_path(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("aether_quota_tests_{}_{}", std::process::id(), tag))
}

fn write_quota_fixture(path: &std::path::Path, body: &str) {
    std::fs::write(path, body).expect("quota fixture write");
}

fn read_game_used(path: &std::path::Path) -> u64 {
    let bytes = std::fs::read(path).expect("quota file read");
    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("quota json parse");
    value["game_used"].as_u64().expect("game_used field")
}

#[test]
fn reserve_increments_and_enforces_the_shared_limit() {
    let path = temp_quota_path("limit");
    let _ = std::fs::remove_file(&path);
    let lock = path.with_extension("lock");
    let _ = std::fs::remove_file(&lock);

    reserve_quota_at(&path, GenerationKind::Game).expect("first reserve succeeds");
    assert_eq!(
        read_game_used(&path),
        1,
        "reserve must persist the increment"
    );

    // Pre-fill the budget to the limit: the next reserve is rejected and the
    // counter must stay pinned at the limit.
    write_quota_fixture(
        &path,
        &format!(
            "{{\"day\":\"{}\",\"game_used\":{},\"workshop_used\":0}}",
            current_est_day(),
            MAX_GAME_GENERATIONS_PER_DAY
        ),
    );
    let denied = reserve_quota_at(&path, GenerationKind::Game)
        .expect_err("budget at the limit must be rejected");
    assert!(
        denied.contains("limit reached"),
        "unexpected error: {denied}"
    );
    assert_eq!(
        read_game_used(&path),
        u64::from(MAX_GAME_GENERATIONS_PER_DAY),
        "a rejected reserve must not change the counters"
    );

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&lock);
}

#[test]
fn release_returns_the_reserved_unit() {
    let path = temp_quota_path("release");
    let _ = std::fs::remove_file(&path);
    let lock = path.with_extension("lock");
    let _ = std::fs::remove_file(&lock);

    let day = reserve_quota_at(&path, GenerationKind::Game).expect("reserve");
    release_quota_at(&path, GenerationKind::Game, &day);
    assert_eq!(read_game_used(&path), 0, "release must give the unit back");
    // Releasing with nothing reserved must not underflow.
    release_quota_at(&path, GenerationKind::Game, &day);
    assert_eq!(read_game_used(&path), 0, "release is saturating");

    // Releasing a reservation from a previous EST day must NOT decrement today's usage.
    reserve_quota_at(&path, GenerationKind::Game).expect("reserve today");
    assert_eq!(read_game_used(&path), 1);
    release_quota_at(&path, GenerationKind::Game, "2000-01-01");
    assert_eq!(
        read_game_used(&path),
        1,
        "stale previous-day release must not decrement today's counter"
    );

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&lock);
}

#[test]
fn day_rollover_resets_the_counters() {
    let path = temp_quota_path("rollover");
    let _ = std::fs::remove_file(&path);
    let lock = path.with_extension("lock");
    let _ = std::fs::remove_file(&lock);

    // Yesterday's budget was exhausted: today's must start fresh.
    write_quota_fixture(
        &path,
        &format!(
            "{{\"day\":\"2000-01-01\",\"game_used\":{},\"workshop_used\":{}}}",
            MAX_GAME_GENERATIONS_PER_DAY, MAX_WORKSHOP_GENERATIONS_PER_DAY
        ),
    );
    reserve_quota_at(&path, GenerationKind::Game).expect("a new fixed-EST day resets the budget");
    reserve_quota_at(&path, GenerationKind::Workshop)
        .expect("the Workshop budget resets with the same day");
    assert_eq!(read_game_used(&path), 1);

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&lock);
}

#[test]
fn corrupt_quota_file_fails_closed_and_quarantines() {
    let dir =
        std::env::temp_dir().join(format!("aether_quota_corrupt_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir create");
    let path = dir.join("hubcap_generation_quota.json");

    write_quota_fixture(&path, "not json at all");
    let err = reserve_quota_at(&path, GenerationKind::Game)
        .expect_err("a corrupt quota file must fail closed instead of resetting the budget");
    assert!(
        err.to_lowercase().contains("corrupt") || err.to_lowercase().contains("unreadable"),
        "unexpected error: {err}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("original corrupt file preserved"),
        "not json at all",
        "corrupt quota file must not be overwritten with a zeroed counter"
    );
    let has_corrupt_copy = std::fs::read_dir(&dir)
        .expect("read temp dir")
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("hubcap_generation_quota.json.corrupt-")
        });
    assert!(
        has_corrupt_copy,
        "a .corrupt-<ts> forensic copy must be created"
    );

    // Release must also refuse to overwrite a corrupt file.
    release_quota_at(&path, GenerationKind::Game, &current_est_day());
    assert_eq!(
        std::fs::read_to_string(&path).expect("original corrupt file still intact"),
        "not json at all"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stale_lock_is_broken_and_cleaned_up() {
    let path = temp_quota_path("stale_lock");
    let _ = std::fs::remove_file(&path);
    let lock = path.with_extension("lock");
    let _ = std::fs::remove_file(&lock);

    // A leftover lock from a crashed holder: older than the stale threshold.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .expect("lock fixture create");
    file.set_modified(SystemTime::now() - Duration::from_secs(60))
        .expect("lock fixture mtime");
    drop(file);

    reserve_quota_at(&path, GenerationKind::Game).expect("a stale lock must be broken, not obeyed");
    assert_eq!(read_game_used(&path), 1);

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&lock);
}

#[test]
fn budgets_are_independent_per_kind() {
    let path = temp_quota_path("kinds");
    let _ = std::fs::remove_file(&path);
    let lock = path.with_extension("lock");
    let _ = std::fs::remove_file(&lock);

    write_quota_fixture(
        &path,
        &format!(
            "{{\"day\":\"{}\",\"game_used\":{},\"workshop_used\":0}}",
            current_est_day(),
            MAX_GAME_GENERATIONS_PER_DAY
        ),
    );
    let denied = reserve_quota_at(&path, GenerationKind::Game).expect_err("game budget is spent");
    assert!(
        denied.contains("game-manifest"),
        "unexpected error: {denied}"
    );
    reserve_quota_at(&path, GenerationKind::Workshop).expect("the Workshop budget is independent");

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&lock);
}
