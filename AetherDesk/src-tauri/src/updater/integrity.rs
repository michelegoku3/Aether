//! SHA-256 and Windows PE FileVersion integrity checks for downloaded updates.

/// Verifies a downloaded update ZIP against its published SHA-256 digest when
/// available. Fails closed on any mismatch; logs the computed digest when the
/// release metadata did not publish one (e.g. older releases or atom fallback).
pub fn verify_file_sha256(
    path: &std::path::Path,
    expected_digest: Option<&str>,
    label: &str,
) -> Result<bool, String> {
    let actual_hex = crate::external_tools::manifest::sha256_file(path)?;
    let Some(raw) = expected_digest.map(str::trim).filter(|s| !s.is_empty()) else {
        crate::desk_log_info!(
            "updater",
            "sm=updater_integrity label={} state=no_published_digest sha256={}",
            label,
            actual_hex
        );
        return Ok(false);
    };
    let expected_hex = raw
        .strip_prefix("sha256:")
        .or_else(|| raw.strip_prefix("SHA256:"))
        .unwrap_or(raw);
    if !actual_hex.eq_ignore_ascii_case(expected_hex) {
        crate::desk_log_error!(
            "updater",
            "sm=updater_integrity label={} state=sha256_mismatch expected={} actual={}",
            label,
            expected_hex,
            actual_hex
        );
        return Err(format!(
            "{label} failed SHA-256 integrity check (expected {expected_hex}, got {actual_hex})"
        ));
    }
    crate::desk_log_info!(
        "updater",
        "sm=updater_integrity label={} state=sha256_verified sha256={}",
        label,
        actual_hex
    );
    Ok(true)
}

/// Compares a Windows PE binary's embedded file version against the expected
/// release tag. Returns `Ok(())` when the embedded version matches the tag's
/// `major.minor.patch` triple or when the file has no PE version resource
/// (e.g. synthetic test stubs). Fails closed on a real version mismatch.
pub fn verify_binary_pe_version_matches_tag(
    binary_path: &std::path::Path,
    expected_tag: &str,
    label: &str,
) -> Result<(), String> {
    let Some((maj, min, pat)) = crate::updater::dll_version::read_file_version(binary_path) else {
        crate::desk_log_debug!(
            "updater",
            "sm=updater_integrity label={} event=pe_version_absent tag={}",
            label,
            expected_tag
        );
        return Ok(());
    };
    let embedded = format!("{maj}.{min}.{pat}");
    let expected = super::version_tag::component_version_from_tag(expected_tag);
    // Strip any prerelease/build suffix from the tag version before comparing
    // against the numeric Windows PE FileVersion triple.
    let expected_core = expected
        .split(['-', '+'])
        .next()
        .unwrap_or(expected.as_str())
        .trim_start_matches('v');
    if !expected_core.is_empty() && embedded != expected_core {
        crate::desk_log_error!(
            "updater",
            "sm=updater_integrity label={} state=pe_version_mismatch tag={} expected={} embedded={}",
            label,
            expected_tag,
            expected_core,
            embedded
        );
        return Err(format!(
            "{label} binary version ({embedded}) does not match release tag {expected_tag} (expected {expected_core})"
        ));
    }
    crate::desk_log_info!(
        "updater",
        "sm=updater_integrity label={} state=pe_version_verified tag={} embedded={}",
        label,
        expected_tag,
        embedded
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_file_sha256_rejects_mismatch_and_accepts_match() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pkg.zip");
        std::fs::write(&file, b"hello-aether").unwrap();
        let actual = crate::external_tools::manifest::sha256_file(&file).unwrap();

        assert!(verify_file_sha256(&file, Some(&format!("sha256:{actual}")), "test").unwrap());
        assert!(!verify_file_sha256(&file, None, "test").unwrap());
        let err = verify_file_sha256(
            &file,
            Some("sha256:0000000000000000000000000000000000000000000000000000000000000000"),
            "test",
        )
        .unwrap_err();
        assert!(err.contains("SHA-256 integrity check"));
    }
}
