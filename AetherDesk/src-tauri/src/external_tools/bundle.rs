//! Strict location of installed on-demand external tool bundles.
//!
//! External tools are downloaded on demand into `<install>/ExternalTools/<Tool>`.
//! `locate_spec` enforces both structural validity and exact version match so
//! AetherDesk never executes an incomplete or outdated bundle.

use crate::external_tools::catalog::{inspect_status_at, ExternalToolSpec, ExternalToolState};
use crate::external_tools::manifest::verify_manifest_integrity;
use std::path::PathBuf;

/// An external tool bundle, verified on disk and ready to use.
#[derive(Debug, Clone)]
pub struct ToolBundle {
    /// Tool root directory (e.g. `<install>/ExternalTools/Steamless`).
    pub dir: PathBuf,
}

/// Locates an installed external tool bundle strictly matching `spec`.
pub fn locate_spec(spec: &ExternalToolSpec) -> Result<ToolBundle, String> {
    locate_spec_at(spec, spec.install_dir())
}

pub(crate) fn locate_spec_at(spec: &ExternalToolSpec, dir: PathBuf) -> Result<ToolBundle, String> {
    let status = inspect_status_at(spec, &dir);
    match status.state {
        ExternalToolState::Ready => {
            verify_manifest_integrity(&dir, spec.id.as_str(), spec.expected_version)?;
            Ok(ToolBundle { dir })
        }
        ExternalToolState::Missing => Err(format!(
            "{} ({}) is not installed.",
            spec.display_name, spec.expected_version
        )),
        ExternalToolState::Corrupted => Err(format!(
            "{} installation is incomplete or corrupted. Reinstall {} to continue.",
            spec.display_name, spec.expected_version
        )),
        ExternalToolState::Outdated => Err(format!(
            "{} update required (installed: {}, required: {}).",
            spec.display_name,
            status.installed_version.as_deref().unwrap_or("unknown"),
            spec.expected_version
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_tools::catalog::{spec_for, ExternalToolId};
    use crate::external_tools::manifest::{
        build_manifest_for_dir, write_manifest, TOOL_VERSION_FILE,
    };
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn locate_spec_at_rejects_tampered_binary() {
        let tmp = TempDir::new().unwrap();
        let spec = spec_for(ExternalToolId::Rclone);
        fs::write(tmp.path().join("rclone.exe"), b"original-exe").unwrap();
        fs::write(tmp.path().join(TOOL_VERSION_FILE), spec.expected_version).unwrap();
        let manifest =
            build_manifest_for_dir(spec.id.as_str(), spec.expected_version, tmp.path()).unwrap();
        write_manifest(tmp.path(), &manifest).unwrap();

        // Sanity check: unmodified bundle passes integrity verification.
        assert!(locate_spec_at(spec, tmp.path().to_path_buf()).is_ok());

        // Tamper with the executable after installation.
        fs::write(tmp.path().join("rclone.exe"), b"tampered-exe").unwrap();

        let err = locate_spec_at(spec, tmp.path().to_path_buf()).unwrap_err();
        assert!(
            err.to_ascii_lowercase().contains("integrity")
                || err.to_ascii_lowercase().contains("sha-256"),
            "unexpected error: {err}"
        );
    }
}
