use crate::external_tools::bundle::locate_spec;
use crate::external_tools::catalog::{spec_for, ExternalToolId};
use std::path::PathBuf;

const STEAMLESS_CLI: &str = "Steamless.CLI.exe";

#[derive(Debug, Clone)]
pub struct SteamlessTool {
    pub cli_path: PathBuf,
    pub working_dir: PathBuf,
}

pub struct SteamlessToolLocator;

impl SteamlessToolLocator {
    pub fn new() -> Self {
        Self
    }

    pub fn locate(&self) -> Result<SteamlessTool, String> {
        let bundle = locate_spec(spec_for(ExternalToolId::Steamless))?;
        Ok(SteamlessTool {
            cli_path: bundle.dir.join(STEAMLESS_CLI),
            working_dir: bundle.dir,
        })
    }
}

impl Default for SteamlessToolLocator {
    fn default() -> Self {
        Self::new()
    }
}
