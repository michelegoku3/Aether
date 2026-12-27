//! Crack hashing helpers: content addressing for originals, payloads and
//! staged files. Backs the recovery inventory (`recovery`) and the atomic
//! publisher (`io`).
use std::fs;
use std::path::Path;

pub(crate) fn optional_hash(path: &Path) -> Result<Option<String>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => hash_file(path).map(Some),
        Ok(_) => Err(format!(
            "Expected a regular crack file at {}",
            path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Inspect {}: {error}", path.display())),
    }
}

pub(crate) fn hash_file(path: &Path) -> Result<String, String> {
    crate::util::fs::sha256_file(path)
}
