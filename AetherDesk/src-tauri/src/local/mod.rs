// Local install engine.
//
// Owns the full "Local download" pipeline for one game:
//   stage each source (zip/rar/7z archive or loose file/folder) → route the
//   staged content into Steam:
//     * `*.lua`      → `<Steam>/config/stplug-in`   (Lua unlock files)
//     * `*.manifest` → `<Steam>/depotcache`         (depot decryption manifests)
//     * anything else → the game's folder in `steamapps/common/<game>`
//
// Lua/manifest files are also mirrored into the per-game
// `AetherData/backup/<app_id>/lua` folder, matching the central Lua-backup
// step of the online download pipeline.
//
// Like the crack engine, this module is deliberately Tauri-agnostic: it only
// needs the App ID, the game name, the Steam root and the list of source
// paths. The thin Tauri command in `commands/local.rs` is just a wrapper
// around it.
mod bulk;
mod routing;
mod single;

pub use bulk::install_bulk_local_pipeline;
#[cfg(test)]
pub(crate) use routing::{app_id_from_lua_stem, classify_local_file, LocalFileKind};
pub use single::install_local_pipeline;
