//! One durable atomic-write path for persisted state (#566, D35).
//!
//! State files (revocations, scheduler/reminder markers, config, bulk-mail
//! budget, store documents) must survive a crash and must never be observed
//! half-written by a concurrent backup. Writing a sibling temp file, fsyncing
//! it, renaming over the target and fsyncing the parent directory gives that
//! guarantee once, instead of five subtly different copies.

use std::io::Write;
use std::path::Path;

/// Write `bytes` to `path` via `path.json.tmp`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path
        .file_name()
        .map(|name| format!("{}.tmp", name.to_string_lossy()))
        .unwrap_or_else(|| "state.tmp".to_string());
    write_atomic_with_tmp(path, &path.with_file_name(name), bytes)
}

/// Write `bytes` through an explicit temp path. Store documents keep their
/// existing `.json.tmp` / `.pdf.tmp` names so the open-time pruning still sees
/// them; both go through the same fsync + rename + parent-fsync discipline.
pub fn write_atomic_with_tmp(path: &Path, tmp: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::File::create(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(tmp, path)?;
    // The rename is the commit point. Parent-directory fsync improves crash
    // durability but failing the operation after the file is already in place
    // would make callers retry a write that landed. Log it and keep success.
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        match std::fs::File::open(dir) {
            Ok(dir) => {
                if let Err(err) = dir.sync_all() {
                    tracing::warn!(error = %err, "state file parent fsync failed");
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "could not open state file parent for fsync");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_replaces_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        write_atomic(&path, b"one").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert!(!path.with_extension("json.tmp").exists());
    }
}
