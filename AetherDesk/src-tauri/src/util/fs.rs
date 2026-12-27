//! Shared filesystem helpers: streaming SHA-256 hashing, link/reparse detection,
//! and enclosed ZIP extraction that refuses path traversal and symlinks.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, BufReader, Read};
use std::path::Path;

/// Computes the lowercase hex SHA-256 digest of a file on disk using streaming reads.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let file =
        fs::File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// True when `metadata` (from `symlink_metadata`) represents a symbolic link or,
/// on Windows, a reparse point such as a directory junction.
pub fn is_symlink_or_reparse_point(metadata: &fs::Metadata) -> bool {
    let linked = metadata.file_type().is_symlink();
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        linked || (metadata.file_attributes() & 0x0400) != 0
    }
    #[cfg(not(windows))]
    {
        linked
    }
}

/// Extracts `zip_path` into `dest_dir`, rejecting traversal paths and symlinks.
pub fn extract_zip_enclosed(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path).map_err(|e| format!("Failed to open ZIP: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Invalid ZIP archive: {e}"))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Failed to read ZIP entry {i}: {e}"))?;
        if entry.is_symlink() {
            return Err(format!("Symlink entry is not allowed in ZIP entry {i}"));
        }
        let relative = entry
            .enclosed_name()
            .ok_or_else(|| format!("Unsafe path in ZIP entry {i}"))?;
        let target = dest_dir.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|e| format!("Failed to create dir {}: {e}", target.display()))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create dir {}: {e}", parent.display()))?;
            }
            let mut out = fs::File::create(&target)
                .map_err(|e| format!("Failed to create file {}: {e}", target.display()))?;
            io::copy(&mut entry, &mut out)
                .map_err(|e| format!("Failed to extract {}: {e}", target.display()))?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    #[test]
    fn sha256_file_computes_known_digest() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hello.txt");
        fs::write(&file, b"hello").unwrap();
        assert_eq!(
            sha256_file(&file).unwrap(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn is_symlink_or_reparse_point_returns_false_for_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("regular.txt");
        fs::write(&file, b"ok").unwrap();
        let meta = fs::symlink_metadata(&file).unwrap();
        assert!(!is_symlink_or_reparse_point(&meta));
    }

    #[test]
    fn extract_zip_enclosed_extracts_valid_entries() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("ok.zip");
        let dest = dir.path().join("out");
        {
            let file = fs::File::create(&zip_path).unwrap();
            let mut writer = ZipWriter::new(file);
            writer
                .start_file("sub/file.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"payload").unwrap();
            writer.finish().unwrap();
        }
        extract_zip_enclosed(&zip_path, &dest).unwrap();
        assert_eq!(
            fs::read_to_string(dest.join("sub/file.txt")).unwrap(),
            "payload"
        );
    }

    #[test]
    fn extract_zip_enclosed_rejects_traversal_and_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let traversal_zip = dir.path().join("traversal.zip");
        let dest = dir.path().join("out");
        {
            let file = fs::File::create(&traversal_zip).unwrap();
            let mut writer = ZipWriter::new(file);
            writer
                .start_file("../escape.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"bad").unwrap();
            writer.finish().unwrap();
        }
        assert!(extract_zip_enclosed(&traversal_zip, &dest).is_err());

        let symlink_zip = dir.path().join("symlink.zip");
        {
            let file = fs::File::create(&symlink_zip).unwrap();
            let mut writer = ZipWriter::new(file);
            writer
                .add_symlink("link", "target", SimpleFileOptions::default())
                .unwrap();
            writer.finish().unwrap();
        }
        let err = extract_zip_enclosed(&symlink_zip, &dest).unwrap_err();
        assert!(err.contains("Symlink"), "unexpected error: {err}");
    }
}
