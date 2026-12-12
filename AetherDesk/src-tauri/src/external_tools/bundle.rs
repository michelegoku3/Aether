//! Strict location of installed on-demand external tool bundles.
//!
//! External tools are downloaded on demand into `<install>/ExternalTools/<Tool>`.
//! `locate_spec` enforces both structural validity and exact version match so
//! AetherDesk never executes an incomplete or outdated bundle.

use crate::external_tools::catalog::{inspect_status_at, ExternalToolSpec, ExternalToolState};
use std::path::PathBuf;

/// An external tool bundle, verified on disk and ready to use.
#[derive(Debug, Clone)]
pub struct ToolBundle {
    /// Tool root directory (e.g. `<install>/ExternalTools/Steamless`).
    pub dir: PathBuf,
}

/// Locates an installed external tool bundle strictly matching `spec`.
pub fn locate_spec(spec: &ExternalToolSpec) -> Result<ToolBundle, String> {
    let dir = spec.install_dir();
    let status = inspect_status_at(spec, &dir);
    match status.state {
        ExternalToolState::Ready => Ok(ToolBundle { dir }),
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
