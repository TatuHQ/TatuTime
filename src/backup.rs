//! Backup/restore (#94). `tatu-time --backup out.tar.gz` archives the whole
//! data dir (users, entries, invoices, vault store, config.json, scheduler
//! state — everything that makes an installation *itself*); `--restore` unpacks
//! it back. The archive is a plain `.tar.gz` with a `manifest.json` recording
//! app version, file list and sha256 checksums, so restores verify integrity
//! and operators can inspect with stock tools.
//!
//! The same module also owns the in-app **ZIP** backups behind Settings →
//! Backup (scheduled daily/weekly/monthly or manual): a plain ZIP of the same
//! tree, written to a sibling `Backup/` folder with a timestamped,
//! company-named file. Its files sit at the archive root, so restoring is
//! "extract into the data directory". Since #614 the first ZIP entry is a
//! `manifest.json` (the same [`Manifest`] shape as the tar path) listing the
//! size and sha256 of every archived file, so `--verify` can check an archive
//! — ZIP or tar.gz — without extracting it. Archives written before #614
//! carry no manifest and fail verification; they still extract by hand.
//! Neither format is encrypted (yet).
//!
//! Refusals protect against data loss: a restore refuses while the live
//! server holds its process-lifetime `.server.lock` (and the store's write
//! lock must be free), and restoring over a non-empty data dir needs
//! `--force`. A restore publishes as one atomic tree swap (#613): the restored
//! data dir is exactly the archive — never a mix of old and new state. A
//! backup containing `secrets.bin` prints a reminder to supply the original
//! vault key, because without it the Settings tab will be unreadable after
//! restore.

use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub app: String,
    pub version: String,
    pub created_at: String,
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("io: {0}")]
    Io(String),
    #[error(
        "the server holds the data-dir write lock — stop it (or scale down) before backup/restore"
    )]
    Locked,
    #[error(
        "another tatu-time server is running against this data dir (its .server.lock is held) — \
         stop it (or scale down) before restore"
    )]
    ServerRunning,
    #[error("destination is not empty; pass --force to overwrite")]
    NotEmpty,
    #[error("archive integrity check failed: {0}")]
    Corrupt(String),
    #[error("unsafe path in archive: {0}")]
    UnsafePath(String),
}

impl From<std::io::Error> for BackupError {
    fn from(e: std::io::Error) -> Self {
        BackupError::Io(e.to_string())
    }
}

/// Collect every regular file under `root` as (relative path, absolute path),
/// sorted and skipping tmp/lock artefacts.
fn walk(root: &Path) -> Result<Vec<(String, PathBuf)>, BackupError> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy().to_string();
            if path.is_dir() {
                // `.restoring` (and any dot-dir) is transient machinery.
                if !name.starts_with('.') {
                    stack.push(path);
                }
                continue;
            }
            // Transient/runtime files are never part of a backup. Dot files
            // like `invoices/.seq.json` ARE kept — the numbering counter must
            // survive a restore too (review B3/D5).
            if name.ends_with(".tmp") || name.ends_with(".lock") {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map_err(|_| BackupError::Io("walk escaped root".into()))?
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            out.push((rel, path));
        }
    }
    out.sort();
    Ok(out)
}

/// Drop a data-root `manifest.json` from a walk (#614 review): the backup
/// format reserves that name for the archive's own first entry, so a data
/// file of that exact name would collide (duplicate-name ZIP entries,
/// ambiguous extraction). The only realistic source is an earlier backup
/// extracted by hand — redundant metadata — so it is left out of the archive
/// rather than archived under a colliding name, and the skip is logged loudly.
/// Nested paths (`customers/manifest.json`) do not collide and stay.
fn reserve_manifest_name(files: Vec<(String, PathBuf)>) -> Vec<(String, PathBuf)> {
    files
        .into_iter()
        .filter(|(rel, _)| {
            if rel == "manifest.json" {
                tracing::warn!(
                    "data dir contains a root manifest.json; the name is reserved \
                     for the backup manifest, so the file was left out of the archive"
                );
                false
            } else {
                true
            }
        })
        .collect()
}

fn finalize_hex(h: &Sha256) -> String {
    h.clone()
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Stream-hash a file (no whole-file read).
fn hash_file(path: &Path) -> Result<(u64, String), BackupError> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok((f.metadata()?.len(), finalize_hex(&h)))
}

/// Take the store's lock file without blocking and **hold it** for the
/// duration (returned `File` releases on drop). The server grabs this same
/// lock briefly around every atomic write, so holding it means: refuse if a
/// write is in flight right now, and block any write that starts while we
/// snapshot — a point-in-time, cross-file-consistent backup.
fn acquire_lock(root: &Path) -> Result<std::fs::File, BackupError> {
    use fs2::FileExt;
    let lock = root.join(".tatutime.lock");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock)
        .map_err(|e| BackupError::Io(e.to_string()))?;
    f.try_lock_exclusive().map_err(|_| BackupError::Locked)?;
    Ok(f)
}

/// Create `out.tar.gz` from the data dir. Returns the manifest file count. A
/// data-root `manifest.json` is left out of the archive: the name is reserved
/// for the manifest entry itself (#614 review).
pub fn create(root: &Path, out: &Path) -> Result<usize, BackupError> {
    if !root.is_dir() {
        return Err(BackupError::Io(format!(
            "data dir {} does not exist",
            root.display()
        )));
    }
    // Lock or fail: never snapshot through an in-flight write, and hold off
    // new writes for the duration of the copy.
    let _lock = acquire_lock(root)?;
    // Two streaming passes (hash, then copy): the archive is never held in
    // memory (review D5) — the lock guarantees nothing changes in between.
    let files = reserve_manifest_name(walk(root)?);
    let mut entries = Vec::new();
    for (rel, abs) in &files {
        let (size, digest) = hash_file(abs)?;
        entries.push(FileEntry {
            path: rel.clone(),
            size,
            sha256: digest,
        });
    }
    let manifest = Manifest {
        app: "tatu-time".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        created_at: jiff::Timestamp::now().to_string(),
        files: entries,
    };
    let manifest_json =
        serde_json::to_vec_pretty(&manifest).map_err(|e| BackupError::Io(e.to_string()))?;

    let file = std::fs::File::create(out)?;
    let mut gz = GzEncoder::new(file, Compression::default());
    tar_write(&mut gz, "manifest.json", &manifest_json)?;
    for (rel, abs) in &files {
        let mut f = std::fs::File::open(abs)?;
        let size = f.metadata()?.len();
        tar_write_stream(&mut gz, rel, &mut f, size)?;
    }
    tar_finish(&mut gz)?;
    gz.finish()?;
    Ok(files.len())
}

/// Restore `in.tar.gz` into `target` (the data dir). Returns operator-facing
/// notes (vault reminder etc.).
///
/// Streaming (review D5): the manifest must be the FIRST entry; each body is
/// copied into a staging folder while hashing, verified against the manifest —
/// memory stays O(1) per file.
///
/// Publishing is one atomic tree swap (#613): the verified staging folder is
/// a **sibling** of the target; on success the old target is renamed aside,
/// the staging folder is renamed into its place, and the old tree is removed.
/// Any failure before the swap leaves the target untouched, and a failure
/// between the two renames rolls the old tree back into place. A restore is
/// therefore all-or-nothing: the restored data dir is exactly the archive
/// (`--force` included — files absent from the archive do not survive), never
/// a mixed union of old and new state a crash could leave half-published. A
/// crash between the two renames parks the old tree in the aside folder; the
/// next restore puts it back before anything else, so a failed retry can
/// never destroy the pre-restore data.
///
/// Refusals: the server holds `<data>/.server.lock` for its whole process
/// lifetime, and the restore refuses while that lock is taken — the old code
/// only took the short-lived store write lock, which a live server acquires
/// and releases around every write, so a restore could slip between two of
/// its writes and mutate its data dir. The store's write lock
/// (`.tatutime.lock`) is still taken as well: it refuses a write in flight
/// and blocks new ones for the duration (the lock file rides along when the
/// target is renamed aside; the held handle keeps it valid until we are
/// done).
pub fn restore(in_path: &Path, target: &Path, force: bool) -> Result<Vec<String>, BackupError> {
    if target.exists() && !force && std::fs::read_dir(target)?.next().is_some() {
        return Err(BackupError::NotEmpty);
    }
    // Staging and the old tree's aside are siblings of the target: a rename
    // is atomic within one filesystem, and the swap renames the whole staging
    // folder into the target's place — which only works while the target is
    // not its own ancestor.
    let Some(name) = target.file_name() else {
        return Err(BackupError::Io(format!(
            "cannot restore into {}: the target has no directory name to stage beside",
            target.display()
        )));
    };
    let parent = target
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let staging = parent.join(format!(".{}.restoring", name.to_string_lossy()));
    let aside = parent.join(format!(".{}.restoring.old", name.to_string_lossy()));
    // The predictable sibling names are this function's machinery: refuse to
    // run over something that is not a folder rather than delete an unrelated
    // collision.
    for transient in [&staging, &aside] {
        if transient.exists() && !transient.is_dir() {
            return Err(BackupError::Io(format!(
                "{} exists and is not a directory; refusing to remove it",
                transient.display()
            )));
        }
    }

    // Crash recovery (#613 review): a previous run may have been killed
    // between the two renames of the swap, leaving the target missing and the
    // old tree parked in `aside` — the only copy of the pre-restore data. Put
    // it back before anything else, so no failure of this run can destroy it.
    // (`create_dir_all` below would otherwise mask the missing target and
    // turn the parked tree into the "both exist" case.)
    if !target.exists() && aside.exists() {
        std::fs::rename(&aside, target)?;
    }
    // An aside beside an existing target means a previous swap completed: the
    // old tree it parked was already destined for removal.
    let clear_aside = target.exists();

    let target_existed = target.exists();
    std::fs::create_dir_all(target)?;
    // Never unpack under a live server: refuse while the process-lifetime
    // `.server.lock` is held. The handle is released when this function
    // returns; the lock file itself stays (the server owns it). Contention is
    // the refusal; any other failure (permissions, read-only fs) is an I/O
    // error, not "server running" (#613 review).
    let _server = match crate::acquire_server_lock_typed(target) {
        Ok(file) => file,
        Err(crate::ServerLockError::Held) => return Err(BackupError::ServerRunning),
        Err(crate::ServerLockError::Io(error)) => return Err(BackupError::Io(error.to_string())),
    };
    // Keep the store's write lock too: refuse a write in flight, block new
    // ones for the duration (#18 seam; the server is already refused above,
    // this is belt-and-braces against any other lock holder).
    let _lock = acquire_lock(target)?;

    // Everything below runs under one cleanup guard: from here on this run
    // owns the data dir, so any failure — a staging folder it cannot create,
    // an archive it cannot open, a manifest or checksum that does not verify
    // — must leave the target exactly as it was: staging removed and, for a
    // data dir that did not exist before, nothing left behind.
    let verified = (|| -> Result<(Vec<String>, bool), BackupError> {
        // Stale leftovers from a crashed run: both are transient machinery
        // this function owns, and their contents were destined for removal
        // anyway.
        let _ = std::fs::remove_dir_all(&staging);
        if clear_aside {
            let _ = std::fs::remove_dir_all(&aside);
        }
        std::fs::create_dir_all(&staging)?;

        let src = std::fs::File::open(in_path)?;
        let mut gz = GzDecoder::new(src);
        let mut notes = Vec::new();

        // 1) manifest (first entry)
        let manifest = match tar_read(&mut gz)? {
            Some((name, bytes)) if sanitize(&name)? == "manifest.json" => {
                serde_json::from_slice::<Manifest>(&bytes)
                    .map_err(|e| BackupError::Corrupt(e.to_string()))?
            }
            Some(_) => return Err(BackupError::Corrupt("manifest.json must be first".into())),
            None => return Err(BackupError::Corrupt("empty archive".into())),
        };
        let mut seen = std::collections::HashSet::new();
        let mut had_vault = false;

        // 2) stream + verify each body
        while let Some((name, mut copy)) = tar_read_stream(&mut gz)? {
            let rel = sanitize(&name)?;
            let entry = manifest
                .files
                .iter()
                .find(|f| f.path == rel)
                .ok_or_else(|| BackupError::Corrupt(format!("{rel}: not in manifest")))?;
            let dest = staging.join(&rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut f = std::fs::File::create(&dest)?;
            let mut h = Sha256::new();
            std::io::copy(&mut TeeReader(&mut h, &mut copy), &mut f)
                .map_err(|e| BackupError::Io(e.to_string()))?;
            let digest = finalize_hex(&h);
            if digest != entry.sha256 {
                return Err(BackupError::Corrupt(format!(
                    "{rel}: sha256 mismatch (archive is older than manifest?)"
                )));
            }
            if rel == "secrets.bin" {
                had_vault = true;
                notes.push(
                    "backup contains the encrypted vault store (secrets.bin): restore \
                     <data>/vault.key together with the data (or supply the external \
                     TATU_SECRET_KEY / TATU_SECRET_KEY_FILE override) or the stored \
                     credentials cannot be decrypted"
                        .into(),
                );
            }
            seen.insert(rel);
        }
        for entry in &manifest.files {
            if !seen.contains(&entry.path) {
                return Err(BackupError::Corrupt(format!(
                    "{} missing from archive",
                    entry.path
                )));
            }
        }
        Ok((notes, had_vault))
    })();
    let (mut notes, had_vault) = match verified {
        Ok(pair) => pair,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            if !target_existed {
                // The data dir did not exist before: leave nothing behind.
                abandon_fresh_target(target);
            }
            return Err(e);
        }
    };

    // 3) publish: one atomic swap of the whole tree (#613). The old code
    // renamed files one at a time with no rollback, so a crash, ENOSPC or
    // permission error mid-publish left a plausible-but-mixed data dir the
    // server would boot and serve — and files absent from the archive
    // survived even with `--force`.
    if let Err(e) = publish_swap(target, &staging, &aside) {
        // The old tree is either untouched (first rename failed) or parked
        // in `aside` (rollback failed too); the staging folder is always
        // ours to remove.
        let _ = std::fs::remove_dir_all(&staging);
        if !target_existed {
            // The data dir did not exist before: leave nothing behind. A
            // failed swap of a fresh target can only have parked this run's
            // own empty directory in `aside`; the next restore clears it.
            abandon_fresh_target(target);
        }
        return Err(e);
    }

    // Operator nudge: a vault store without its key is unreadable on boot.
    let key_present = std::env::var("TATU_SECRET_KEY")
        .ok()
        .or_else(|| std::env::var("TATU_SECRET_KEY_FILE").ok())
        .is_some_and(|v| !v.is_empty());
    if !key_present && had_vault {
        notes.push(
            "WARNING: no TATU_SECRET_KEY(_FILE) is set in this environment, but the \
             backup carries a vault store."
                .into(),
        );
    }
    Ok(notes)
}

/// Publish a verified restore as one atomic tree swap (#613): rename the
/// current `target` aside, rename the verified `staging` folder into its
/// place, then remove the old tree. Both renames live in the same parent
/// directory (the same filesystem), so the published data dir is either the
/// old one or the new one — never a mix.
///
/// If the second rename fails, the old tree — still intact in `aside` — is
/// renamed back into place before the error is reported, so a failed publish
/// leaves `target` untouched. A failure to remove the old tree afterwards is
/// not fatal (the new tree is already in place and correct); it is logged,
/// and the next restore clears the leftover.
fn publish_swap(target: &Path, staging: &Path, aside: &Path) -> Result<(), BackupError> {
    publish_swap_with(target, staging, aside, &std_fs_rename)
}

fn std_fs_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

/// [`publish_swap`] with the renames injected, so the rollback branch can be
/// tested without racing the real filesystem (#613 review).
fn publish_swap_with(
    target: &Path,
    staging: &Path,
    aside: &Path,
    rename: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), BackupError> {
    rename(target, aside)?;
    if let Err(e) = rename(staging, target) {
        // The old tree is still on disk in `aside`: put it back so the
        // target survives the failed publish untouched.
        return match rename(aside, target) {
            Ok(()) => Err(BackupError::Io(e.to_string())),
            Err(rollback) => Err(BackupError::Io(format!(
                "{e}; the rollback failed too ({rollback}): the previous data dir \
                 is parked at {}",
                aside.display()
            ))),
        };
    }
    match std::fs::remove_dir_all(aside) {
        Ok(()) => Ok(()),
        Err(e) => {
            tracing::warn!(
                error = %e,
                path = %aside.display(),
                "restore published, but the previous data tree could not be removed \
                 (a leftover dot-folder; the next restore clears it)"
            );
            Ok(())
        }
    }
}

/// A restore that failed before publishing must leave the target untouched —
/// including when the data dir did not exist yet and this run created it (the
/// lock acquisition leaves `.server.lock` and `.tatutime.lock` behind). This
/// removes exactly what the run itself created. Best-effort and conservative:
/// `remove_dir` fails unless the directory is empty, so a tree a concurrent
/// process started filling survives untouched, and a `ServerRunning` refusal
/// (which means someone else holds the lock) never reaches this path.
fn abandon_fresh_target(target: &Path) {
    let _ = std::fs::remove_file(target.join(".server.lock"));
    let _ = std::fs::remove_file(target.join(".tatutime.lock"));
    let _ = std::fs::remove_dir(target);
}

/// One streamed archive entry: name + seekable body cursor.
type ArchiveEntry = (String, std::io::Cursor<Vec<u8>>);

/// Read one tar entry (name + body). The body is held one-file-at-a-time —
/// memory is O(largest file), not O(whole data dir) as before (review D5).
fn tar_read_stream<R: Read>(r: &mut R) -> Result<Option<ArchiveEntry>, BackupError> {
    let mut header = [0u8; 512];
    if !read_exact_or_eof(r, &mut header)? {
        return Ok(None);
    }
    if header.iter().all(|b| *b == 0) {
        return Ok(None);
    }
    let name = cstr(&header[0..100]);
    let size = octal(&header[124..136])? as usize;
    if size > MAX_ENTRY_BYTES {
        return Err(BackupError::Corrupt(format!(
            "archive entry {name:?} declares {size} bytes, above the {MAX_ENTRY_BYTES} byte cap"
        )));
    }
    let pad = (512 - (size % 512)) % 512;
    // Caller consumes `size` bytes; we leave body in the stream, and the pad
    // is skipped after the copy. To keep the API honest we wrap the reader:
    // copy exactly size, then consume pad.
    let mut limiter = r.take(size as u64);
    let mut body = Vec::new();
    std::io::Read::read_to_end(&mut limiter, &mut body)
        .map_err(|e| BackupError::Io(e.to_string()))?;
    let mut discard = [0u8; 512];
    let mut left = pad;
    while left > 0 {
        let n = left.min(512);
        r.read_exact(&mut discard[..n])?;
        left -= n;
    }
    Ok(Some((name, std::io::Cursor::new(body))))
}

/// Tee bytes through a hasher while copying.
struct TeeReader<'a, H: sha2::Digest, R>(&'a mut H, &'a mut R);
impl<R: Read, H: sha2::Digest> Read for TeeReader<'_, H, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.1.read(buf)?;
        self.0.update(&buf[..n]);
        Ok(n)
    }
}

/// Reject absolute paths and any `..` component; keep plain relative paths.
fn sanitize(name: &str) -> Result<String, BackupError> {
    let p = Path::new(name);
    if p.is_absolute() {
        return Err(BackupError::UnsafePath(name.into()));
    }
    for c in p.components() {
        if matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(BackupError::UnsafePath(name.into()));
        }
    }
    Ok(name.to_string())
}

// --------------------------------------------------------- minimal tar ustar --
// 512-byte headers; regular files only; paths are short by construction (the
// data-dir layout is shallow). Private to this module, round-trip tested.
// ustar field layout: name 0..100, mode 100..108, uid 108..116, gid 116..124,
// size 124..136, mtime 136..148, chksum 148..156, typeflag 156, linkname
// 157..257, magic 257..263 ("ustar\0"), version 263..265 ("00").

fn tar_header<W: Write>(w: &mut W, name: &str, size: u64) -> Result<(), BackupError> {
    if name.len() > 99 {
        return Err(BackupError::Io(format!("path too long for tar: {name}")));
    }
    let mut header = [b' '; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    write_octal(&mut header[100..108], 0o644);
    write_octal(&mut header[108..116], 0);
    write_octal(&mut header[116..124], 0);
    write_octal(&mut header[124..136], size);
    write_octal(
        &mut header[136..148],
        jiff::Timestamp::now().as_second() as u64,
    );
    header[156] = b'0'; // regular file
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    // The checksum covers the header with its own field read as spaces (b' '
    // is already the fill value).
    let sum: u32 = header.iter().map(|b| *b as u32).sum();
    let cs = format!("{sum:06o}\0 ");
    header[148..156].copy_from_slice(cs.as_bytes());
    w.write_all(&header)?;
    Ok(())
}

fn write_octal(field: &mut [u8], value: u64) {
    let n = field.len();
    // (n-1) digits of zero-padded octal, then a NUL terminator.
    let s = format!("{value:0>width$o}", width = n - 1);
    let bytes = s.as_bytes();
    let take = bytes.len().min(n - 1);
    field[..n - 1 - take].fill(b'0');
    field[n - 1 - take..n - 1].copy_from_slice(&bytes[bytes.len() - take..]);
    field[n - 1] = b'\0';
}

/// Tar entry sourced from a reader — the archive never holds a file body.
fn tar_write_stream<W: Write, R: Read>(
    w: &mut W,
    name: &str,
    r: &mut R,
    size: u64,
) -> Result<(), BackupError> {
    tar_header(w, name, size)?;
    let mut limiter = r.take(size);
    std::io::copy(&mut limiter, w).map_err(|e| BackupError::Io(e.to_string()))?;
    let pad = (512 - (size % 512)) % 512;
    if pad > 0 {
        w.write_all(&vec![0u8; pad as usize])?;
    }
    Ok(())
}

fn tar_write<W: Write>(w: &mut W, name: &str, bytes: &[u8]) -> Result<(), BackupError> {
    tar_header(w, name, bytes.len() as u64)?;
    w.write_all(bytes)?;
    let pad = (512 - (bytes.len() % 512)) % 512;
    if pad > 0 {
        w.write_all(&vec![0u8; pad])?;
    }
    Ok(())
}

fn tar_finish<W: Write>(w: &mut W) -> Result<(), BackupError> {
    w.write_all(&[0u8; 1024])?; // two zero blocks terminate the archive
    Ok(())
}

/// Largest single archive entry accepted on restore. The largest legitimate
/// file is an archived PDF (8 MiB); 64 MiB leaves generous headroom while a
/// corrupt header cannot request a multi-gigabyte allocation.
const MAX_ENTRY_BYTES: usize = 64 * 1024 * 1024;

fn tar_read<R: Read>(r: &mut R) -> Result<Option<(String, Vec<u8>)>, BackupError> {
    let mut header = [0u8; 512];
    if !read_exact_or_eof(r, &mut header)? {
        return Ok(None);
    }
    if header.iter().all(|b| *b == 0) {
        return Ok(None); // end-of-archive block
    }
    let name = cstr(&header[0..100]);
    let size = octal(&header[124..136])? as usize;
    if size > MAX_ENTRY_BYTES {
        return Err(BackupError::Corrupt(format!(
            "archive entry {name:?} declares {size} bytes, above the {MAX_ENTRY_BYTES} byte cap"
        )));
    }
    let mut bytes = vec![0u8; size];
    r.read_exact(&mut bytes)?;
    let pad = (512 - (size % 512)) % 512;
    let mut discard = [0u8; 512];
    if pad > 0 {
        r.read_exact(&mut discard[..pad])?;
    }
    Ok(Some((name, bytes)))
}

fn read_exact_or_eof<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<bool, BackupError> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = r.read(&mut buf[filled..])?;
        if n == 0 {
            return Ok(filled != 0); // partial header is corruption; none is EOF
        }
        filled += n;
    }
    Ok(true)
}

/// Tar text fields are NUL-terminated *and* space-padded; trim both.
fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end])
        .trim_end_matches(' ')
        .to_string()
}

fn octal(field: &[u8]) -> Result<u64, BackupError> {
    let s = cstr(field);
    let s = s.trim();
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| BackupError::Corrupt(format!("bad octal {s:?}")))
}

// ============================================================ ZIP backups ==
//
// The operator CLI above archives to `.tar.gz` with a sha256 manifest. The
// in-app feature (Settings → Backup) writes a plain ZIP instead: every file
// below the data directory, at the archive root, so restoring is literally
// "extract this into the data directory". No encryption (yet) — the archive
// contains `secrets.bin` and `vault.key` exactly like the data directory does.

use std::sync::{Arc, Mutex};

use crate::appconfig::AppConfig;
use crate::scheduler::Job;
use crate::time::*;

/// The fixed middle of a backup file name. `list_backups` uses it to recognise
/// the files this feature owns, so unrelated ZIPs in the folder are ignored.
pub const FILE_MARKER: &str = "_tatutime-backup_";

/// Where backups live: a `Backup` folder next to the data directory, which is
/// the project-root `Backup/` for the default `./Data` and the volume-mounted
/// `/Backup` in the hardened image. `TATU_BACKUP_DIR` overrides it.
#[must_use]
pub fn directory(root: &Path) -> PathBuf {
    match root.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("Backup"),
        _ => PathBuf::from("Backup"),
    }
}

/// Resolve the backup directory from the operator override, falling back to
/// [`directory`]. An empty override is ignored (the environment seam treats an
/// empty string as unset elsewhere too).
#[must_use]
pub fn configured_directory(root: &Path, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    env("TATU_BACKUP_DIR")
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| directory(root))
}

/// Lower-case ASCII slug of the company name for the file name, matching
/// `capyabarasolutionsltda` from "Capyabara Solutions Ltda". Non-ASCII and
/// punctuation are dropped; an empty name becomes `tatutime`.
#[must_use]
pub fn company_slug(name: &str) -> String {
    let slug: String = name
        .chars()
        .filter_map(|c| {
            if c.is_ascii_alphanumeric() {
                Some(c.to_ascii_lowercase())
            } else {
                None
            }
        })
        .take(60)
        .collect();
    if slug.is_empty() {
        "tatutime".to_string()
    } else {
        slug
    }
}

/// `<datetime>_tatutime-backup_<company>.zip`, timestamped in the server's
/// local time zone (the same zone the schedule uses). Colons are replaced by
/// hyphens so the name is portable.
#[must_use]
pub fn file_name(now: ZonedDateTime, company: &str) -> String {
    format!(
        "{}_tatutime-backup_{}.zip",
        now.strftime("%Y-%m-%d_%H-%M-%S"),
        company_slug(company)
    )
}

/// Collect every regular file under `root`, skipping transient artefacts and
/// the backup destination (which may sit inside the data directory when
/// `TATU_BACKUP_DIR` points there).
fn walk_for_zip(root: &Path, skip: &[PathBuf]) -> Result<Vec<(String, PathBuf)>, BackupError> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy().to_string();
            if path.is_dir() {
                if !name.starts_with('.') && !skip.iter().any(|s| path.starts_with(s)) {
                    stack.push(path);
                }
                continue;
            }
            if skip.contains(&path) {
                continue;
            }
            if name.ends_with(".tmp") || name.ends_with(".lock") {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map_err(|_| BackupError::Io("walk escaped root".into()))?
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            out.push((rel, path));
        }
    }
    out.sort();
    Ok(out)
}

/// Create a ZIP of the data directory at `out`. Returns the number of data
/// files written (the `manifest.json` entry is not counted). The archive holds
/// the files at its root (no `Data/` prefix), so extracting it into the data
/// directory restores an installation.
///
/// The store's write lock is held for the duration, exactly like the CLI
/// snapshot, so the archive is point-in-time consistent. Two passes run under
/// that one lock (#614): every data file is hashed first, then the manifest
/// and the bodies are written — the first ZIP entry is always `manifest.json`,
/// so the archive carries its own sha256 proof and `--verify` can check it. A
/// data-root `manifest.json` is left out of the archive: the name is reserved
/// for that entry (#614 review).
pub fn create_zip(root: &Path, out: &Path) -> Result<usize, BackupError> {
    if !root.is_dir() {
        return Err(BackupError::Io(format!(
            "data dir {} does not exist",
            root.display()
        )));
    }
    let _lock = acquire_lock(root)?;
    let parent = out.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".{}.tmp",
        out.file_name().unwrap_or_default().to_string_lossy()
    ));
    let mut skip = vec![out.to_path_buf(), tmp.clone()];
    // If the destination is inside the data directory, never archive it (a
    // backup must not recursively contain itself or its siblings).
    if parent.starts_with(root) && parent != root {
        skip.push(parent.to_path_buf());
    }
    // The root `manifest.json` name is reserved for the archive's own first
    // entry (#614 review): a data file of that name is left out, loudly.
    let files = reserve_manifest_name(walk_for_zip(root, &skip)?);

    // Pass 1: hash every data file (streaming, like the tar path) so the
    // manifest always describes the bytes that go into the archive. The lock
    // guarantees nothing changes between the two passes.
    let mut manifest_files = Vec::with_capacity(files.len());
    for (rel, abs) in &files {
        let (size, digest) = hash_file(abs)?;
        manifest_files.push(FileEntry {
            path: rel.clone(),
            size,
            sha256: digest,
        });
    }
    let manifest = Manifest {
        app: "tatu-time".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        created_at: jiff::Timestamp::now().to_string(),
        files: manifest_files,
    };
    let manifest_json =
        serde_json::to_vec_pretty(&manifest).map_err(|e| BackupError::Io(e.to_string()))?;

    let result = (|| -> Result<(), BackupError> {
        let file = std::fs::File::create(&tmp)?;
        let mut writer = zip::ZipWriter::new(std::io::BufWriter::new(file));
        // Pass 2: the manifest is the FIRST entry (#614), so a verifier can
        // anchor on it; the store never reads it back as a document.
        let manifest_options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);
        writer
            .start_file("manifest.json", manifest_options)
            .map_err(|e| BackupError::Io(format!("zip entry manifest.json: {e}")))?;
        writer
            .write_all(&manifest_json)
            .map_err(|e| BackupError::Io(format!("zip body manifest.json: {e}")))?;
        for (rel, abs) in &files {
            let mut source = std::fs::File::open(abs)?;
            // Keep key material and the vault store private after extraction;
            // ordinary documents use the usual 0644.
            let mode = if matches!(
                rel.as_str(),
                "secrets.bin" | "vault.key" | "session.key" | ".tatutime.lock"
            ) {
                0o600
            } else {
                0o644
            };
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(mode);
            writer
                .start_file(rel.clone(), options)
                .map_err(|e| BackupError::Io(format!("zip entry {rel}: {e}")))?;
            std::io::copy(&mut source, &mut writer)
                .map_err(|e| BackupError::Io(format!("zip body {rel}: {e}")))?;
        }
        writer
            .finish()
            .map_err(|e| BackupError::Io(format!("zip finish: {e}")))?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    std::fs::rename(&tmp, out)?;
    Ok(files.len())
}

// ------------------------------------------------------------ verification --
//
// #614: an archive an admin can produce without shelling in must be checkable
// the same way. Both formats carry a `manifest.json` as the FIRST entry; the
// verifier recomputes every sha256 from the archive bytes and never trusts the
// declared values. Strict by design: every entry must be listed exactly once,
// missing or extra files fail, and a truncated archive fails (the ZIP central
// directory is gone, or a body read hits its end early).

/// Verify a backup archive against its sha256 manifest, without extracting
/// anything. Dispatches on the file name (`.zip` vs `.tar.gz`/`.tgz`), falling
/// back to the magic bytes for unknown names. Returns the number of data files
/// verified.
///
/// Archives written before #614 carry no manifest and fail with a clear
/// message — they remain extractable by hand, they just cannot be proven.
pub fn verify(path: &Path) -> Result<u64, BackupError> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.ends_with(".zip") {
        return verify_zip(path);
    }
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        return verify_tar_gz(path);
    }
    // Unknown extension: sniff the magic bytes (ZIP `PK\x03\x04`, gzip
    // `\x1f\x8b`) so a renamed archive still verifies.
    let mut head = [0u8; 4];
    let mut file = std::fs::File::open(path)?;
    let mut filled = 0usize;
    while filled < head.len() {
        let n = file.read(&mut head[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    match head {
        [b'P', b'K', 3, 4] => verify_zip(path),
        [0x1f, 0x8b, ..] => verify_tar_gz(path),
        _ => Err(BackupError::Io(format!(
            "{}: unrecognized archive format (expected .zip or .tar.gz)",
            path.display()
        ))),
    }
}

/// The manifest's file list by path, refusing a manifest that lists one path
/// twice (a duplicate would make "listed exactly once" ambiguous).
fn index_manifest(
    manifest: &Manifest,
) -> Result<std::collections::BTreeMap<&str, &FileEntry>, BackupError> {
    let mut map = std::collections::BTreeMap::new();
    for entry in &manifest.files {
        if map.insert(entry.path.as_str(), entry).is_some() {
            return Err(BackupError::Corrupt(format!(
                "manifest lists {} twice",
                entry.path
            )));
        }
    }
    Ok(map)
}

fn check_entry(rel: &str, entry: &FileEntry, total: u64, digest: &str) -> Result<(), BackupError> {
    if total != entry.size {
        return Err(BackupError::Corrupt(format!(
            "{rel}: {} bytes in archive, manifest says {}",
            total, entry.size
        )));
    }
    if digest != entry.sha256 {
        return Err(BackupError::Corrupt(format!(
            "{rel}: sha256 mismatch (archive is damaged or tampered with)"
        )));
    }
    Ok(())
}

/// Stream a reader through a hasher, bounded memory (64 KiB buffer).
fn stream_hash<R: Read>(reader: &mut R, h: &mut Sha256) -> Result<u64, std::io::Error> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok(total);
        }
        h.update(&buf[..n]);
        total += n as u64;
    }
}

/// Verification reads a closed archive: an I/O failure there means the file
/// is truncated or damaged — corruption — so report it as such rather than as
/// an environment error (#614 review).
fn as_corrupt(error: BackupError) -> BackupError {
    match error {
        BackupError::Io(message) => {
            BackupError::Corrupt(format!("archive could not be read: {message}"))
        }
        other => other,
    }
}

/// Verify a `.tar.gz` CLI archive: the manifest must be the first entry, then
/// every body is streamed and hashed against it. Nothing is written.
pub fn verify_tar_gz(path: &Path) -> Result<u64, BackupError> {
    let src = std::fs::File::open(path)?;
    let mut gz = GzDecoder::new(src);
    let manifest = match tar_read(&mut gz).map_err(as_corrupt)? {
        Some((name, bytes)) if sanitize(&name)? == "manifest.json" => {
            serde_json::from_slice::<Manifest>(&bytes)
                .map_err(|e| BackupError::Corrupt(format!("manifest.json: {e}")))?
        }
        Some(_) => {
            return Err(BackupError::Corrupt(
                "manifest.json must be the first entry".into(),
            ));
        }
        None => return Err(BackupError::Corrupt("empty archive".into())),
    };
    let mut expected = index_manifest(&manifest)?;
    let mut verified = 0u64;
    while let Some((name, mut body)) = tar_read_stream(&mut gz).map_err(as_corrupt)? {
        let rel = sanitize(&name)?;
        if rel == "manifest.json" {
            // The name is reserved for the first entry (#614 review); a second
            // body entry of the same name is a corrupt or repacked archive.
            return Err(BackupError::Corrupt(
                "duplicate manifest.json entry in archive".into(),
            ));
        }
        let entry = expected
            .remove(rel.as_str())
            .ok_or_else(|| BackupError::Corrupt(format!("{rel}: not in manifest")))?;
        let mut h = Sha256::new();
        let total = std::io::copy(&mut TeeReader(&mut h, &mut body), &mut std::io::sink())
            .map_err(|e| BackupError::Corrupt(format!("{rel}: {e}")))?;
        check_entry(&rel, entry, total, &finalize_hex(&h))?;
        verified += 1;
    }
    if let Some((missing, _)) = expected.iter().next() {
        return Err(BackupError::Corrupt(format!(
            "{missing} is missing from the archive"
        )));
    }
    Ok(verified)
}

fn zip_entry<'a>(
    archive: &'a mut zip::ZipArchive<std::fs::File>,
    index: usize,
) -> Result<zip::read::ZipFile<'a, std::fs::File>, BackupError> {
    archive
        .by_index(index)
        .map_err(|e| BackupError::Corrupt(format!("zip entry {index}: {e}")))
}

/// Verify a `.zip` in-app archive: `manifest.json` must be the FIRST entry
/// (#614), then every entry is streamed and hashed against it — the ZIP's own
/// CRC guards the compressed stream, the manifest guards the content. Directory
/// entries carry no bytes and are skipped; anything else unlisted fails.
/// Nothing is written.
pub fn verify_zip(path: &Path) -> Result<u64, BackupError> {
    let file = std::fs::File::open(path).map_err(|e| BackupError::Io(e.to_string()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| BackupError::Corrupt(format!("{}: {e}", path.display())))?;
    if archive.is_empty() {
        return Err(BackupError::Corrupt(
            "archive carries no manifest.json (written before #614?)".into(),
        ));
    }
    // Duplicate central-directory names would make entry iteration ambiguous
    // (the reader counts unique names); refuse rather than verify a subset
    // (#614 review).
    if archive.has_duplicate_names() {
        return Err(BackupError::Corrupt(
            "duplicate file names in central directory".into(),
        ));
    }
    // Scoped: the entry reader borrows the archive (and runs Drop code), so
    // it must be gone before the body loop borrows the archive again.
    let manifest = {
        let mut first = zip_entry(&mut archive, 0)?;
        let first_name = first
            .name()
            .map_err(|e| BackupError::Corrupt(format!("manifest entry name: {e}")))?;
        if first_name != "manifest.json" {
            return Err(BackupError::Corrupt(
                "manifest.json must be the first entry".into(),
            ));
        }
        if first.size() > MAX_ENTRY_BYTES as u64 {
            return Err(BackupError::Corrupt(
                "manifest.json declares more bytes than the entry cap".into(),
            ));
        }
        let mut bytes = Vec::new();
        first
            .read_to_end(&mut bytes)
            .map_err(|e| BackupError::Corrupt(format!("manifest.json: {e}")))?;
        serde_json::from_slice::<Manifest>(&bytes)
            .map_err(|e| BackupError::Corrupt(format!("manifest.json: {e}")))?
    };
    let mut expected = index_manifest(&manifest)?;
    let mut verified = 0u64;
    for index in 1..archive.len() {
        let mut entry = zip_entry(&mut archive, index)?;
        if entry.is_dir() {
            continue; // directory entries carry no bytes
        }
        let name = entry
            .name()
            .map_err(|e| BackupError::Corrupt(format!("zip entry {index} name: {e}")))?;
        let rel = sanitize(&name)?;
        if rel == "manifest.json" {
            // The name is reserved for the first entry (#614 review); a second
            // body entry of the same name is a corrupt or repacked archive.
            return Err(BackupError::Corrupt(
                "duplicate manifest.json entry in archive".into(),
            ));
        }
        let listed = expected
            .remove(rel.as_str())
            .ok_or_else(|| BackupError::Corrupt(format!("{rel}: not in manifest")))?;
        let mut h = Sha256::new();
        let total = stream_hash(&mut entry, &mut h)
            .map_err(|e| BackupError::Corrupt(format!("{rel}: {e}")))?;
        check_entry(&rel, listed, total, &finalize_hex(&h))?;
        verified += 1;
    }
    if let Some((missing, _)) = expected.iter().next() {
        return Err(BackupError::Corrupt(format!(
            "{missing} is missing from the archive"
        )));
    }
    Ok(verified)
}

/// A backup that was just written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedBackup {
    pub file_name: String,
    pub size_bytes: u64,
    pub created_at: Timestamp,
}

/// A ZIP found in the backup directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFile {
    pub file_name: String,
    pub size_bytes: u64,
    pub created_at: Timestamp,
}

/// Write a new backup into `destination`, choosing a unique name when two runs
/// land in the same second.
pub fn run_in(
    destination: &Path,
    root: &Path,
    company: &str,
    now: Timestamp,
) -> Result<CreatedBackup, BackupError> {
    std::fs::create_dir_all(destination)?;
    let local = now.to_zoned_datetime(TimeZone::system());
    let base = file_name(local, company);
    let mut name = base.clone();
    let mut out = destination.join(&name);
    let mut counter = 1u32;
    while out.exists() {
        let stem = base.trim_end_matches(".zip");
        name = format!("{stem}-{counter}.zip");
        out = destination.join(&name);
        counter += 1;
    }
    let files = create_zip(root, &out)?;
    let size_bytes = std::fs::metadata(&out)?.len();
    tracing::info!(files, file = %name, "backup written");
    Ok(CreatedBackup {
        file_name: name,
        size_bytes,
        created_at: now,
    })
}

/// List the backups in `destination`, newest first. A missing directory is
/// empty, not an error (nothing has been backed up yet).
pub fn list_backups_in(destination: &Path) -> Result<Vec<BackupFile>, BackupError> {
    let entries = match std::fs::read_dir(destination) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(BackupError::Io(error.to_string())),
    };
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".zip") || !name.contains(FILE_MARKER) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let created_at = metadata
            .modified()
            .ok()
            .and_then(|modified| Timestamp::try_from(modified).ok())
            .unwrap_or_else(Timestamp::now);
        out.push(BackupFile {
            file_name: name,
            size_bytes: metadata.len(),
            created_at,
        });
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    Ok(out)
}

/// Backup cadence. Weekly runs on Monday and monthly on the 1st; the admin UI
/// says so next to the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cadence {
    Daily,
    Weekly,
    Monthly,
}

impl Cadence {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "daily" => Some(Self::Daily),
            "weekly" => Some(Self::Weekly),
            "monthly" => Some(Self::Monthly),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
        }
    }
}

fn at(date: CivilDate, hour: u32, minute: u32) -> CivilDateTime {
    date.at(
        i8::try_from(hour).expect("validated 0..=23"),
        i8::try_from(minute).expect("validated 0..=59"),
        0,
        0,
    )
}

fn first_of_month(date: CivilDate) -> CivilDate {
    date.first_of_month()
}

/// The most recent scheduled occurrence at or before `now`.
#[must_use]
pub fn last_occurrence(
    now: CivilDateTime,
    cadence: Cadence,
    (hour, minute): (u32, u32),
) -> CivilDateTime {
    let today = now.date();
    match cadence {
        Cadence::Daily => {
            let today_at = at(today, hour, minute);
            if today_at <= now {
                today_at
            } else {
                at(today - 1.days(), hour, minute)
            }
        }
        Cadence::Weekly => {
            // Monday of the current ISO week, then step back a week when this
            // week's Monday time has not arrived yet.
            let back = i64::from(today.weekday().to_monday_zero_offset());
            let monday = today - back.days();
            let monday_at = at(monday, hour, minute);
            if monday_at <= now {
                monday_at
            } else {
                at(monday - 7.days(), hour, minute)
            }
        }
        Cadence::Monthly => {
            let first = first_of_month(today);
            let first_at = at(first, hour, minute);
            if first_at <= now {
                first_at
            } else {
                let previous = first - 1.days();
                at(first_of_month(previous), hour, minute)
            }
        }
    }
}

/// The next scheduled occurrence strictly after `now`.
#[must_use]
pub fn next_occurrence(
    now: CivilDateTime,
    cadence: Cadence,
    (hour, minute): (u32, u32),
) -> CivilDateTime {
    let today = now.date();
    match cadence {
        Cadence::Daily => {
            let today_at = at(today, hour, minute);
            if today_at > now {
                today_at
            } else {
                at(today + 1.days(), hour, minute)
            }
        }
        Cadence::Weekly => {
            let back = i64::from(today.weekday().to_monday_zero_offset());
            let monday = today - back.days();
            let monday_at = at(monday, hour, minute);
            if monday_at > now {
                monday_at
            } else {
                at(monday + 7.days(), hour, minute)
            }
        }
        Cadence::Monthly => {
            let first = first_of_month(today);
            let first_at = at(first, hour, minute);
            if first_at > now {
                first_at
            } else {
                let next = first
                    .checked_add(1.month())
                    .expect("calendar month within range");
                at(next, hour, minute)
            }
        }
    }
}

/// Map a local wall-clock instant to UTC, tolerating a DST gap/overlap.
/// A skipped wall time (spring-forward) resolves to the first existing instant
/// after it, so the schedule fires once rather than once per minute while the
/// clock is inside the gap.
fn local_to_utc(naive: CivilDateTime, zone: TimeZone) -> Option<Timestamp> {
    zone.to_ambiguous_zoned_datetime(naive)
        .compatible()
        .ok()
        .map(|zoned| zoned.timestamp())
}

/// Whether a backup is due at `now`: the last one is older than the most
/// recent scheduled occurrence. With no backup yet, the first tick runs one
/// immediately (so enabling the feature does not wait for tomorrow).
#[must_use]
pub fn is_due(now: Timestamp, cadence: Cadence, time: (u32, u32), last: Option<Timestamp>) -> bool {
    is_due_in(&TimeZone::system(), now, cadence, time, last)
}

/// [`is_due`] in a chosen zone — the zone `TimeZone::system()` answers in
/// production, passed explicitly so a DST gap can be tested without moving
/// the process clock.
#[must_use]
fn is_due_in(
    zone: &TimeZone,
    now: Timestamp,
    cadence: Cadence,
    time: (u32, u32),
    last: Option<Timestamp>,
) -> bool {
    let local_now = now.to_zoned_datetime(zone.clone()).datetime();
    let occurrence = last_occurrence(local_now, cadence, time);
    is_due_for(local_to_utc(occurrence, zone.clone()), last, now)
}

/// The due decision, given the UTC instant of the most recent scheduled
/// occurrence. Split out of [`is_due_in`] because the unresolvable-slot arms
/// cannot be reached through a real zone — `local_to_utc` resolves a DST
/// gap to the first instant after the wall time rather than failing, and
/// only errors for a civil time the zone cannot represent at all — so the
/// arms are pinned directly at this helper instead.
#[must_use]
fn is_due_for(at: Option<Timestamp>, last: Option<Timestamp>, now: Timestamp) -> bool {
    match (at, last) {
        // A gap shifts the wall time forward, so the resolved instant can sit
        // AFTER `now`: `02:30` on 2026-03-08 in America/New_York becomes `03:30`,
        // and every 60 s tick from 03:00 to 03:30 would otherwise look "due"
        // (#509: ~30 full archives, each holding the store's exclusive lock).
        // A scheduled occurrence only fires once it has actually happened, and
        // once only: `at > last` keeps the archive count at one per occurrence.
        (Some(at), Some(last)) => at <= now && at > last,
        (Some(at), None) => at <= now,
        // A wall-clock time the local zone skipped must not block backups, but
        // it must not storm either: without a resolvable occurrence, at most
        // one run per day.
        (None, Some(last)) => now - last >= SignedDuration::from_hours(23),
        (None, None) => true,
    }
}

/// `next_occurrence` expressed in UTC, for the admin status payload.
#[must_use]
pub fn next_run(now: Timestamp, cadence: Cadence, time: (u32, u32)) -> Option<Timestamp> {
    let local_now = now.to_zoned_datetime(TimeZone::system()).datetime();
    let next = next_occurrence(local_now, cadence, time);
    Some(next_run_at(local_to_utc(next, TimeZone::system()), now))
}

/// [`next_run`]'s answer once the next occurrence is resolved: when the zone
/// cannot represent the slot at all, name the next day rather than leaving
/// the admin payload blank. Pairs with [`is_due_for`]'s one-run-per-day rule.
#[must_use]
fn next_run_at(at: Option<Timestamp>, now: Timestamp) -> Timestamp {
    at.unwrap_or(next_run_fallback(now))
}

#[must_use]
fn next_run_fallback(now: Timestamp) -> Timestamp {
    now + 24.hours()
}

fn company_name(root: &Path, cfg: &AppConfig, env: &dyn Fn(&str) -> Option<String>) -> String {
    let profile = std::fs::read(root.join("org_profile.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<crate::domain::OrgProfile>(&bytes).ok())
        .unwrap_or_default();
    let fallback = cfg.get_str("org_name", env);
    crate::pdf::Org::resolve(&profile, &fallback).name
}

/// Environment lookup shared with `AppState` (the job resolves the same
/// `TATU_*` keys as the request handlers).
pub type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The scheduler job behind Settings → Backup. It fires every minute, reads the
/// live configuration on each tick (so an edit applies without a restart) and
/// writes at most one archive per scheduled occurrence.
pub struct BackupJob {
    root: PathBuf,
    cfg: Arc<Mutex<Arc<AppConfig>>>,
    env: EnvLookup,
    audit: Arc<crate::audit::AuditLog>,
}

impl BackupJob {
    #[must_use]
    pub fn new(
        root: impl Into<PathBuf>,
        cfg: Arc<Mutex<Arc<AppConfig>>>,
        env: EnvLookup,
        audit: Arc<crate::audit::AuditLog>,
    ) -> Self {
        Self {
            root: root.into(),
            cfg,
            env,
            audit,
        }
    }
}

impl Job for BackupJob {
    fn name(&self) -> &str {
        "backup"
    }

    fn interval_secs(&self) -> i64 {
        60
    }

    fn run(&self, now: Timestamp) {
        let cfg = crate::mutex_ext::lock(&self.cfg).clone();
        let env = |key: &str| (self.env)(key);
        if !cfg.get_bool("backup_enabled", &env) {
            return;
        }
        let cadence =
            Cadence::parse(&cfg.get_str("backup_cadence", &env)).unwrap_or(Cadence::Daily);
        let time = crate::appconfig::parse_time_of_day(&cfg.get_str("backup_time", &env))
            .unwrap_or((2, 0));
        let destination = configured_directory(&self.root, &env);
        let last = match list_backups_in(&destination) {
            Ok(files) => files.first().map(|file| file.created_at),
            Err(error) => {
                tracing::warn!(error = %error, "backup directory could not be read; skipping this tick");
                return;
            }
        };
        if !is_due(now, cadence, time, last) {
            return;
        }
        let company = company_name(&self.root, &cfg, &env);
        match run_in(&destination, &self.root, &company, now) {
            Ok(created) => {
                self.audit.record("backup_created", &created.file_name, now);
                tracing::info!(file = %created.file_name, "scheduled backup created");
            }
            Err(error) => tracing::warn!(error = %error, "scheduled backup failed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header_with_size(size: usize) -> Vec<u8> {
        let mut header = vec![0u8; 512];
        header[..4].copy_from_slice(b"test");
        let field = format!("{:011o}\0", size);
        header[124..136].copy_from_slice(field.as_bytes());
        header
    }

    #[test]
    fn an_oversized_entry_is_rejected_before_allocating() {
        let mut archive = std::io::Cursor::new(header_with_size(MAX_ENTRY_BYTES + 1));
        assert!(matches!(
            tar_read(&mut archive),
            Err(BackupError::Corrupt(_))
        ));
        let mut archive = std::io::Cursor::new(header_with_size(MAX_ENTRY_BYTES + 1));
        assert!(matches!(
            tar_read_stream(&mut archive),
            Err(BackupError::Corrupt(_))
        ));
    }

    fn seed_data(dir: &Path) {
        std::fs::create_dir_all(dir.join("invoices")).unwrap();
        std::fs::write(dir.join("users.json"), b"[{\"id\":\"a\"}]").unwrap();
        std::fs::write(dir.join("invoices/INV-1.json"), b"{\"total\":99}").unwrap();
        std::fs::write(dir.join("secrets.bin"), b"encrypted blob").unwrap();
        std::fs::write(dir.join("config.json"), b"{\"reminder_days\":10}").unwrap();
        // transient file must be skipped
        std::fs::write(dir.join("users.json.tmp"), b"partial").unwrap();
    }

    #[test]
    fn archived_pdf_round_trips_with_intact_sha256() {
        // #113: the archive under invoices/ is a non-JSON file the backup
        // walk already covers; prove the PDF bytes survive untouched and the
        // manifest checksum matches the original.
        use sha2::{Digest, Sha256};
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let pdf = b"%PDF-1.4\n\x80\x81\xfe rest of the invoice document".to_vec();
        std::fs::write(src.path().join("invoices/INV-1.pdf"), &pdf).unwrap();
        let original_sha = Sha256::digest(&pdf);

        let archive = hold.path().join("out.tar.gz");
        create(src.path(), &archive).unwrap();
        let dst = tempfile::tempdir().unwrap();
        restore(&archive, dst.path(), false).unwrap();

        let restored = std::fs::read(dst.path().join("invoices/INV-1.pdf")).unwrap();
        assert_eq!(restored, pdf, "PDF bytes round-trip byte-for-byte");
        assert_eq!(Sha256::digest(&restored), original_sha);
        // `restore()` verifies each file's manifest sha256 as it streams (it
        // returns Corrupt on any mismatch), so a clean restore is the proof
        // the archived PDF's checksum survived the round-trip.
        let _ = &hold;
    }

    #[test]
    fn backup_restore_roundtrip_with_checksums() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap(); // archive lives outside the backup root
        seed_data(src.path());
        let archive = hold.path().join("out.tar.gz");
        let n = create(src.path(), &archive).unwrap();
        assert_eq!(n, 4, "tmp file excluded");

        let dst = tempfile::tempdir().unwrap();
        let notes = restore(&archive, dst.path(), false).unwrap();
        assert!(
            std::fs::read_to_string(dst.path().join("users.json"))
                .unwrap()
                .contains("a")
        );
        assert!(
            std::fs::read_to_string(dst.path().join("invoices/INV-1.json"))
                .unwrap()
                .contains("99")
        );
        assert_eq!(
            std::fs::read(dst.path().join("secrets.bin")).unwrap(),
            b"encrypted blob"
        );
        assert!(!dst.path().join("users.json.tmp").exists());
        assert!(notes.iter().any(|x| x.contains("secrets.bin")));
        let _ = &hold;

        // Restore over a non-empty dir is refused without --force.
        assert!(matches!(
            restore(&archive, dst.path(), false),
            Err(BackupError::NotEmpty)
        ));
        assert!(restore(&archive, dst.path(), true).is_ok());
        let _ = std::fs::remove_file(&archive);
    }

    /// #613: the restored target is exactly the archive. `--force` used to
    /// union the old and new state (files absent from the archive survived),
    /// and a crash mid-publish could leave a mixed tree; the atomic swap makes
    /// both impossible, and no staging/aside folder is left beside the target.
    #[test]
    fn force_restore_replaces_the_target_exactly() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = hold.path().join("out.tar.gz");
        create(src.path(), &archive).unwrap();

        // Target that holds the archive's files plus stale ones the archive
        // does not carry.
        let dst = hold.path().join("data");
        std::fs::create_dir_all(dst.join("stale-dir")).unwrap();
        std::fs::write(dst.join("stale.json"), b"not in the archive").unwrap();
        std::fs::write(dst.join("stale-dir/old.json"), b"old").unwrap();
        std::fs::write(dst.join("users.json"), b"stale users").unwrap();

        restore(&archive, &dst, true).unwrap();

        assert_eq!(
            std::fs::read(dst.join("users.json")).unwrap(),
            b"[{\"id\":\"a\"}]"
        );
        assert!(
            !dst.join("stale.json").exists(),
            "a file absent from the archive does not survive --force"
        );
        assert!(
            !dst.join("stale-dir").exists(),
            "a stale folder absent from the archive does not survive --force"
        );
        assert!(dst.join("invoices/INV-1.json").is_file());
        assert!(dst.join("config.json").is_file());
        // No stray transient machinery beside the target.
        assert!(
            !hold.path().join(".data.restoring").exists()
                && !hold.path().join(".data.restoring.old").exists(),
            "staging and the old tree are gone after a successful swap"
        );
    }

    /// #613: the server holds `.server.lock` for its whole process lifetime.
    /// While that lock is taken the restore must refuse — the old code only
    /// took the short-lived store write lock, which a live server releases
    /// between writes, so it could mutate a live data dir. The refusal leaves
    /// the target untouched; once the server stops, the restore proceeds.
    #[test]
    fn restore_refuses_while_the_server_lock_is_held() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = hold.path().join("out.tar.gz");
        create(src.path(), &archive).unwrap();

        let dst = hold.path().join("data");
        seed_data(&dst);
        let server = crate::acquire_server_lock(&dst).expect("server lock");
        let before: Vec<String> = walk(&dst)
            .unwrap()
            .into_iter()
            .map(|(rel, _)| rel)
            .collect();

        let err = restore(&archive, &dst, true).unwrap_err();
        assert!(
            matches!(err, BackupError::ServerRunning),
            "unexpected error: {err}"
        );
        let after: Vec<String> = walk(&dst)
            .unwrap()
            .into_iter()
            .map(|(rel, _)| rel)
            .collect();
        assert_eq!(before, after, "the refused restore touched nothing");
        assert!(
            !hold.path().join(".data.restoring").exists(),
            "no staging folder is left behind by a refusal"
        );
        drop(server);

        // The server stopped: the same restore now succeeds.
        restore(&archive, &dst, true).unwrap();
        assert_eq!(
            std::fs::read(dst.join("users.json")).unwrap(),
            b"[{\"id\":\"a\"}]"
        );
    }

    /// #613: verification happens entirely inside the staging folder — a
    /// corrupt archive fails before anything is published. The target keeps
    /// its own bytes and no stray staging folder remains.
    #[test]
    fn a_corrupt_archive_leaves_the_target_untouched() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = hold.path().join("out.tar.gz");
        create(src.path(), &archive).unwrap();
        // Tamper with a payload byte so a sha256 check fails mid-verify.
        let bytes = std::fs::read(&archive).unwrap();
        let mut plain = Vec::new();
        GzDecoder::new(bytes.as_slice())
            .read_to_end(&mut plain)
            .unwrap();
        let pos = plain
            .windows(b"\"total\":99".len())
            .position(|w| w == b"\"total\":99")
            .unwrap();
        plain[pos + 9] = b'8';
        let mut enc = std::io::Cursor::new(Vec::new());
        {
            let mut g = GzEncoder::new(&mut enc, Compression::default());
            g.write_all(&plain).unwrap();
        }
        std::fs::write(&archive, enc.into_inner()).unwrap();

        let dst = hold.path().join("data");
        seed_data(&dst);
        let before = std::fs::read(dst.join("invoices/INV-1.json")).unwrap();

        assert!(matches!(
            restore(&archive, &dst, true),
            Err(BackupError::Corrupt(_))
        ));
        assert_eq!(
            std::fs::read(dst.join("invoices/INV-1.json")).unwrap(),
            before,
            "the target keeps its own bytes when verification fails"
        );
        assert!(
            !hold.path().join(".data.restoring").exists(),
            "the staging folder is removed on failure"
        );
    }

    /// #613: a restore of a data dir that does not exist yet leaves nothing
    /// behind when verification fails — no empty directory, no lock files the
    /// run created, no stray staging folder.
    #[test]
    fn a_failed_restore_of_a_missing_target_leaves_nothing_behind() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = hold.path().join("out.tar.gz");
        create(src.path(), &archive).unwrap();
        // Flip a payload byte so the sha256 check fails mid-verify.
        let bytes = std::fs::read(&archive).unwrap();
        let mut plain = Vec::new();
        GzDecoder::new(bytes.as_slice())
            .read_to_end(&mut plain)
            .unwrap();
        let pos = plain
            .windows(b"\"total\":99".len())
            .position(|w| w == b"\"total\":99")
            .unwrap();
        plain[pos + 9] = b'8';
        let mut enc = std::io::Cursor::new(Vec::new());
        {
            let mut g = GzEncoder::new(&mut enc, Compression::default());
            g.write_all(&plain).unwrap();
        }
        let tampered = hold.path().join("tampered.tar.gz");
        std::fs::write(&tampered, enc.into_inner()).unwrap();

        let dst = hold.path().join("fresh");
        assert!(!dst.exists());
        assert!(matches!(
            restore(&tampered, &dst, false),
            Err(BackupError::Corrupt(_))
        ));
        assert!(
            !dst.exists(),
            "a failed restore of a missing target leaves nothing behind"
        );
        assert!(
            !hold.path().join(".fresh.restoring").exists(),
            "no stray staging folder"
        );

        // A missing archive path leaves nothing behind either: the open
        // failure runs through the same cleanup guard as verification.
        let dst2 = hold.path().join("fresh2");
        assert!(matches!(
            restore(&hold.path().join("nope.tar.gz"), &dst2, false),
            Err(BackupError::Io(_))
        ));
        assert!(
            !dst2.exists(),
            "a missing archive leaves nothing behind either"
        );

        // The untouched path still works: a clean archive restores into the
        // missing dir.
        restore(&archive, &dst, false).unwrap();
        assert!(dst.join("users.json").is_file());
    }

    /// #613 review (blocker): a crash between the two renames leaves the
    /// target missing and the old tree parked in the aside folder — the only
    /// copy of the pre-restore data. A retry must recover the parked tree
    /// first: a failed retry (corrupt archive) must not destroy it.
    #[test]
    fn a_retry_recovers_the_parked_tree_before_verifying() {
        let hold = tempfile::tempdir().unwrap();
        let target = hold.path().join("data");
        let staging = hold.path().join(".data.restoring");
        let aside = hold.path().join(".data.restoring.old");
        // The crash state: target missing, aside holds the pre-restore data,
        // a partial staging folder is left behind.
        std::fs::create_dir_all(aside.join("keep")).unwrap();
        std::fs::write(aside.join("keep/old.json"), b"old").unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("partial.json"), b"partial").unwrap();

        // A valid archive whose first entry is not the manifest: the retry
        // fails while reading the manifest, after the parked tree was
        // already recovered.
        let bad = hold.path().join("bad.tar.gz");
        let mut plain = Vec::new();
        {
            let mut g = GzEncoder::new(&mut plain, Compression::default());
            tar_write(&mut g, "not-manifest.json", b"{}").unwrap();
            tar_finish(&mut g).unwrap();
            g.finish().unwrap();
        }
        std::fs::write(&bad, plain).unwrap();
        let err = restore(&bad, &target, true).unwrap_err();
        assert!(
            matches!(err, BackupError::Corrupt(_)),
            "unexpected error: {err}"
        );
        assert!(
            target.join("keep/old.json").is_file(),
            "the parked tree was recovered before anything else"
        );
        assert!(
            !staging.exists(),
            "the failed retry removed its staging folder"
        );
    }

    /// The same crash state, but the retry succeeds: the recovered pre-restore
    /// tree is replaced by the archive exactly, with no mixing and no
    /// transient leftovers.
    #[test]
    fn a_successful_retry_after_a_crash_replaces_the_tree() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = hold.path().join("out.tar.gz");
        create(src.path(), &archive).unwrap();

        let target = hold.path().join("data");
        let staging = hold.path().join(".data.restoring");
        let aside = hold.path().join(".data.restoring.old");
        // The crash state: target missing, old tree parked.
        std::fs::create_dir_all(aside.join("keep")).unwrap();
        std::fs::write(aside.join("keep/old.json"), b"old").unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("partial.json"), b"partial").unwrap();

        restore(&archive, &target, true).unwrap();

        assert!(
            target.join("users.json").is_file(),
            "the archive is installed"
        );
        assert!(
            !target.join("keep").exists(),
            "the recovered pre-restore tree does not mix into the restored one"
        );
        assert!(
            !aside.exists() && !staging.exists(),
            "no transient leftovers beside the target"
        );
    }

    /// #613 review: the rollback branch of the swap. The publish rename fails
    /// (injected — the real thing cannot be forced without racing the
    /// filesystem); the old tree, intact in `aside`, is renamed back into
    /// place and the target survives untouched.
    #[test]
    fn a_rollback_after_a_failed_publish_rename_leaves_the_target_intact() {
        let hold = tempfile::tempdir().unwrap();
        let target = hold.path().join("data");
        let staging = hold.path().join(".data.restoring");
        let aside = hold.path().join(".data.restoring.old");
        std::fs::create_dir_all(target.join("keep")).unwrap();
        std::fs::write(target.join("keep/old.json"), b"old").unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("new.json"), b"new").unwrap();

        // Real renames, except the second one (staging -> target), which
        // fails the way ENOTEMPTY would if something recreated the target
        // mid-swap.
        let calls = std::cell::Cell::new(0u32);
        let err = publish_swap_with(&target, &staging, &aside, &|from, to| {
            let n = calls.get();
            calls.set(n + 1);
            if n == 1 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "injected publish failure",
                ));
            }
            std::fs::rename(from, to)
        })
        .unwrap_err();
        assert!(matches!(err, BackupError::Io(_)), "unexpected: {err}");
        assert_eq!(calls.get(), 3, "the rollback rename was attempted");
        assert!(
            target.join("keep/old.json").is_file(),
            "the old tree was rolled back into place"
        );
        assert!(
            !aside.exists(),
            "the aside is gone after a successful rollback"
        );
        assert!(
            staging.join("new.json").is_file(),
            "staging survives for the caller to clean up"
        );
    }

    /// #613: a publish that cannot start (here: a stale `aside` the rename
    /// cannot replace) fails with the target untouched — the swap is
    /// all-or-nothing, never half-applied.
    #[test]
    fn a_failed_publish_swap_leaves_the_target_untouched() {
        let hold = tempfile::tempdir().unwrap();
        let target = hold.path().join("data");
        let staging = hold.path().join(".data.restoring");
        let aside = hold.path().join(".data.restoring.old");
        std::fs::create_dir_all(target.join("keep")).unwrap();
        std::fs::write(target.join("keep/old.json"), b"old").unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("new.json"), b"new").unwrap();
        // A stale, non-empty `aside` makes the first rename fail (ENOTEMPTY).
        std::fs::create_dir_all(aside.join("stale")).unwrap();

        let err = publish_swap(&target, &staging, &aside).unwrap_err();
        assert!(matches!(err, BackupError::Io(_)), "unexpected: {err}");
        assert!(
            target.join("keep/old.json").is_file(),
            "the target was never touched"
        );
        assert!(
            staging.join("new.json").is_file(),
            "staging survives for the caller to clean up"
        );
        assert!(aside.join("stale").is_file() || aside.join("stale").is_dir());
    }

    #[test]
    fn tampered_archive_fails_verification() {
        let src = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = src.path().join("out.tar.gz");
        create(src.path(), &archive).unwrap();
        // Flip a byte inside the payload region (past headers of file #2).
        let bytes = std::fs::read(&archive).unwrap();
        // Re-pack raw: decode gz, edit, re-encode.
        let mut plain = Vec::new();
        GzDecoder::new(bytes.as_slice())
            .read_to_end(&mut plain)
            .unwrap();
        let pos = plain
            .windows(b"\"total\":99".len())
            .position(|w| w == b"\"total\":99")
            .unwrap();
        plain[pos + 9] = b'8'; // 99 -> 98
        let mut enc = std::io::Cursor::new(Vec::new());
        {
            let mut g = GzEncoder::new(&mut enc, Compression::default());
            g.write_all(&plain).unwrap();
        }
        std::fs::write(&archive, enc.into_inner()).unwrap();
        let dst = tempfile::tempdir().unwrap();
        assert!(matches!(
            restore(&archive, dst.path(), false),
            Err(BackupError::Corrupt(_))
        ));
    }

    #[test]
    fn path_traversal_in_archive_is_rejected() {
        assert!(sanitize("a/b.json").is_ok());
        assert!(matches!(
            sanitize("../evil"),
            Err(BackupError::UnsafePath(_))
        ));
        assert!(matches!(
            sanitize("/etc/passwd"),
            Err(BackupError::UnsafePath(_))
        ));
    }

    // ------------------------------------------------------ ZIP backups ----

    #[test]
    fn zip_round_trips_data_files_without_transient_artefacts() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let destination = hold.path().join("Backup");

        let created = run_in(
            &destination,
            src.path(),
            "Capyabara Solutions Ltda",
            Timestamp::now(),
        )
        .unwrap();
        assert!(
            created.file_name.contains(FILE_MARKER)
                && created.file_name.ends_with("_capyabarasolutionsltda.zip"),
            "unexpected name: {}",
            created.file_name
        );
        let archive = destination.join(&created.file_name);
        assert!(archive.is_file());
        assert_eq!(
            created.size_bytes,
            std::fs::metadata(&archive).unwrap().len()
        );

        let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
        let mut names: Vec<String> = (0..zip.len())
            .map(|i| zip.by_index(i).unwrap().name().unwrap().to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "config.json".to_string(),
                "invoices/INV-1.json".to_string(),
                "manifest.json".to_string(),
                "secrets.bin".to_string(),
                "users.json".to_string(),
            ],
            "the #614 manifest joins the archive; tmp/lock files stay excluded \
             and data files stay at the archive root"
        );
        let mut body = String::new();
        zip.by_name("users.json")
            .unwrap()
            .read_to_string(&mut body)
            .unwrap();
        assert!(body.contains("\"a\""));

        let listed = list_backups_in(&destination).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].file_name, created.file_name);
    }

    /// Hex sha256 of a byte slice, for comparing against manifest entries.
    fn hex_sha256(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Read a ZIP's entries into memory as (name, body) pairs — only for
    /// small test archives.
    fn read_zip_entries(archive: &Path) -> Vec<(String, Vec<u8>)> {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(archive).unwrap()).unwrap();
        let mut out = Vec::new();
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).unwrap();
            let name = entry.name().unwrap().to_string();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            out.push((name, bytes));
        }
        out
    }

    fn write_zip_entries(path: &Path, entries: &[(String, Vec<u8>)]) {
        let mut out = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in entries {
            out.start_file(name.clone(), options).unwrap();
            out.write_all(body).unwrap();
        }
        out.finish().unwrap();
    }

    /// #614: the manifest is the first ZIP entry and describes exactly the
    /// archived bytes — path, size and sha256 of every data file.
    #[test]
    fn zip_manifest_is_the_first_entry_and_matches_every_data_file() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = hold.path().join("backup.zip");
        let n = create_zip(src.path(), &archive).unwrap();
        assert_eq!(n, 4, "the manifest entry is not a data file");

        let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
        let mut first = zip.by_index(0).unwrap();
        assert_eq!(first.name().unwrap(), "manifest.json");
        let mut bytes = Vec::new();
        first.read_to_end(&mut bytes).unwrap();
        let manifest: Manifest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(manifest.app, "tatu-time");
        assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
        let mut paths: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![
                "config.json",
                "invoices/INV-1.json",
                "secrets.bin",
                "users.json"
            ],
            "the manifest lists exactly the archived data files"
        );
        for entry in &manifest.files {
            let original = std::fs::read(src.path().join(&entry.path)).unwrap();
            assert_eq!(entry.size, original.len() as u64, "{} size", entry.path);
            assert_eq!(entry.sha256, hex_sha256(&original), "{} sha256", entry.path);
        }
        // The archive agrees with its own manifest.
        assert_eq!(verify_zip(&archive).unwrap(), 4);
        assert_eq!(verify(&archive).unwrap(), 4, "extension dispatch");
    }

    /// #614: a body swapped after the manifest was written fails verification
    /// (the manifest still describes the original bytes).
    #[test]
    fn verify_zip_rejects_tampered_content() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = hold.path().join("backup.zip");
        create_zip(src.path(), &archive).unwrap();

        let mut entries = read_zip_entries(&archive);
        let users = entries
            .iter_mut()
            .find(|(name, _)| name == "users.json")
            .unwrap();
        users.1 = b"[{\"id\":\"b\"}]".to_vec();
        let tampered = hold.path().join("tampered.zip");
        write_zip_entries(&tampered, &entries);
        assert!(matches!(
            verify_zip(&tampered),
            Err(BackupError::Corrupt(_))
        ));
    }

    /// #614: truncation, a missing manifest (pre-#614 archives), a
    /// tampered manifest, and entries missing from or extra to the manifest
    /// all fail verification with `Corrupt`.
    #[test]
    fn verify_zip_rejects_truncated_manifestless_and_inconsistent_archives() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = hold.path().join("backup.zip");
        create_zip(src.path(), &archive).unwrap();
        let entries = read_zip_entries(&archive);

        // Truncated: the central directory is gone, the ZIP cannot even open.
        let truncated = hold.path().join("truncated.zip");
        let bytes = std::fs::read(&archive).unwrap();
        std::fs::write(&truncated, &bytes[..bytes.len() / 2]).unwrap();
        assert!(verify_zip(&truncated).is_err(), "truncated archive");

        // A pre-#614 ZIP: data files but no manifest at all.
        let plain = hold.path().join("plain.zip");
        write_zip_entries(
            &plain,
            &[("users.json".to_string(), b"[{\"id\":\"a\"}]".to_vec())],
        );
        assert!(matches!(verify_zip(&plain), Err(BackupError::Corrupt(_))));

        // A manifest that describes different bytes than the archive holds.
        let mut lying = entries.clone();
        let manifest = lying
            .iter_mut()
            .find(|(name, _)| name == "manifest.json")
            .unwrap();
        let mut parsed: Manifest = serde_json::from_slice(&manifest.1).unwrap();
        parsed.files[0].sha256 = "0".repeat(64);
        manifest.1 = serde_json::to_vec(&parsed).unwrap();
        let bogus = hold.path().join("bogus-manifest.zip");
        write_zip_entries(&bogus, &lying);
        assert!(matches!(verify_zip(&bogus), Err(BackupError::Corrupt(_))));

        // A listed file missing from the archive.
        let dropped: Vec<(String, Vec<u8>)> = entries
            .iter()
            .filter(|(name, _)| name != "users.json")
            .cloned()
            .collect();
        let missing = hold.path().join("missing.zip");
        write_zip_entries(&missing, &dropped);
        assert!(matches!(verify_zip(&missing), Err(BackupError::Corrupt(_))));

        // An entry the manifest does not list.
        let mut extra = entries.clone();
        extra.push(("extra.json".to_string(), b"{}".to_vec()));
        let surplus = hold.path().join("extra.zip");
        write_zip_entries(&surplus, &extra);
        assert!(matches!(verify_zip(&surplus), Err(BackupError::Corrupt(_))));
    }

    /// #614: `verify` also checks CLI tar.gz archives (same manifest shape,
    /// same strictness) and refuses unrecognized formats.
    #[test]
    fn verify_dispatches_tar_gz_and_rejects_unknown_formats() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = hold.path().join("out.tar.gz");
        create(src.path(), &archive).unwrap();
        assert_eq!(verify(&archive).unwrap(), 4);
        assert_eq!(verify_tar_gz(&archive).unwrap(), 4);

        // Repack the tar with a flipped body byte (99 -> 98): the manifest
        // still describes the original, so verification must catch it.
        let bytes = std::fs::read(&archive).unwrap();
        let mut plain = Vec::new();
        GzDecoder::new(bytes.as_slice())
            .read_to_end(&mut plain)
            .unwrap();
        let pos = plain
            .windows(b"\"total\":99".len())
            .position(|w| w == b"\"total\":99")
            .unwrap();
        plain[pos + 9] = b'8';
        let mut enc = std::io::Cursor::new(Vec::new());
        {
            let mut g = GzEncoder::new(&mut enc, Compression::default());
            g.write_all(&plain).unwrap();
        }
        let tampered = hold.path().join("tampered.tar.gz");
        std::fs::write(&tampered, enc.into_inner()).unwrap();
        assert!(matches!(verify(&tampered), Err(BackupError::Corrupt(_))));

        // A file that is neither ZIP nor gzip is refused by name and magic.
        let junk = hold.path().join("notes.txt");
        std::fs::write(&junk, b"not an archive").unwrap();
        assert!(verify(&junk).is_err());
    }

    /// #614: extracting a ZIP into a data directory leaves the root
    /// `manifest.json` behind; the store must not read it as a document and
    /// every real document still reads.
    #[test]
    fn store_reads_a_data_dir_with_a_restored_zip_manifest() {
        use crate::store::Store;
        use uuid::Uuid;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root).unwrap();
        let customer = crate::domain::Customer {
            id: Uuid::new_v4(),
            name: "Acme".into(),
            currency: crate::domain::Currency("EUR".into()),
            default_rate_minor: 6000,
            active: true,
            email: String::new(),
            payment_terms: None,
            invoice_notes: String::new(),
            invoice_subject: String::new(),
            invoice_prefix: Default::default(),
            address: None,
            contacts: vec![],
            tax_hundredths: 0,
            discount_hundredths: 0,
            payment_details: None,
            legal_id: String::new(),
        };
        store.put_customer(&customer).unwrap();
        drop(store);

        let hold = tempfile::tempdir().unwrap();
        let archive = hold.path().join("backup.zip");
        create_zip(&root, &archive).unwrap();
        // The store also lays down its dot-file side indexes; the count is not
        // the point — the customer document and the manifest are.
        assert!(verify_zip(&archive).unwrap() >= 1);

        // Restore by hand: extract EVERY entry — including the root
        // manifest.json — into the data directory.
        let restored = dir.path().join("restored");
        std::fs::create_dir_all(&restored).unwrap();
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).unwrap();
            let rel = entry.name().unwrap().to_string();
            let dest = restored.join(&rel);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            let mut out = std::fs::File::create(&dest).unwrap();
            std::io::copy(&mut entry, &mut out).unwrap();
        }
        assert!(restored.join("manifest.json").is_file());

        let store = Store::open(&restored).unwrap();
        let customers = store.list_customers().unwrap();
        assert_eq!(customers.len(), 1, "the customer document survives");
        assert_eq!(customers[0].id, customer.id);
        assert!(
            restored.join("manifest.json").is_file(),
            "the store leaves the unknown root file alone"
        );
    }

    /// #614 review: a data file literally named `manifest.json` collides with
    /// the archive's reserved first entry. Both creators leave it out (loudly
    /// logged) instead of emitting a duplicate-name archive, the file stays on
    /// disk untouched, and the archive still verifies.
    #[test]
    fn a_root_manifest_json_data_file_is_left_out_of_both_archives() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        std::fs::write(src.path().join("manifest.json"), b"operator file").unwrap();

        let archive = hold.path().join("out.zip");
        let n = create_zip(src.path(), &archive).unwrap();
        assert_eq!(n, 4, "the reserved name is not a data file");
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
        let manifest_entries = (0..zip.len())
            .filter(|index| {
                let entry = zip.by_index(*index).unwrap();
                &*entry.name().unwrap() == "manifest.json"
            })
            .count();
        assert_eq!(
            manifest_entries, 1,
            "exactly one manifest.json: the archive's own"
        );
        assert_eq!(verify_zip(&archive).unwrap(), 4);

        let tar = hold.path().join("out.tar.gz");
        assert_eq!(create(src.path(), &tar).unwrap(), 4);
        assert_eq!(verify_tar_gz(&tar).unwrap(), 4);

        // The operator's file is untouched on disk.
        assert_eq!(
            std::fs::read(src.path().join("manifest.json")).unwrap(),
            b"operator file"
        );
    }

    /// #614 review: a tar archive carrying a SECOND body entry named
    /// `manifest.json` (duplicate names, ambiguous extraction) is refused,
    /// and a truncated tar reports `Corrupt`, not `Io`.
    #[test]
    fn verify_rejects_duplicate_tar_manifest_entries_and_truncation() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let archive = hold.path().join("backup.zip");
        create_zip(src.path(), &archive).unwrap();

        // tar: the manifest, then a body entry reusing the reserved name.
        let manifest_bytes = {
            let mut zip = zip::ZipArchive::new(std::fs::File::open(&archive).unwrap()).unwrap();
            let mut first = zip.by_index(0).unwrap();
            let mut bytes = Vec::new();
            first.read_to_end(&mut bytes).unwrap();
            bytes
        };
        let tar = hold.path().join("doubled.tar.gz");
        let file = std::fs::File::create(&tar).unwrap();
        let mut gz = GzEncoder::new(file, Compression::default());
        tar_write(&mut gz, "manifest.json", &manifest_bytes).unwrap();
        tar_write(&mut gz, "manifest.json", b"{}").unwrap();
        tar_finish(&mut gz).unwrap();
        gz.finish().unwrap();
        assert!(matches!(verify_tar_gz(&tar), Err(BackupError::Corrupt(_))));

        // A tar truncated inside the manifest: Corrupt, not Io (#614 review).
        let clean = hold.path().join("clean.tar.gz");
        create(src.path(), &clean).unwrap();
        let bytes = std::fs::read(&clean).unwrap();
        let truncated = hold.path().join("truncated.tar.gz");
        std::fs::write(&truncated, &bytes[..200.min(bytes.len())]).unwrap();
        assert!(matches!(
            verify_tar_gz(&truncated),
            Err(BackupError::Corrupt(_))
        ));
    }

    /// #614 review: a hand-built ZIP with two entries named `manifest.json`
    /// is refused. `ZipWriter` itself refuses to produce one (it keys entries
    /// by name), so only a hand-built or repacked archive can carry a
    /// duplicate — and `verify_zip` must not trust the first entry and carry
    /// on. The manifest here is valid and the one data file verifies, so the
    /// refusal can only come from the duplicate name itself.
    #[test]
    fn verify_rejects_a_handcrafted_duplicate_manifest_zip() {
        /// CRC-32 (IEEE), the polynomial ZIP uses.
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in bytes {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xEDB8_8320_u32.wrapping_mul(crc & 1));
                }
            }
            !crc
        }
        let users = b"[]".to_vec();
        let manifest_body = format!(
            "{{\"app\":\"tatu-time\",\"version\":\"0\",\"created_at\":\"0\",\
             \"files\":[{{\"path\":\"users.json\",\"size\":{},\"sha256\":\"{}\"}}]}}",
            users.len(),
            hex_sha256(&users)
        )
        .into_bytes();
        let entries: Vec<(&str, Vec<u8>)> = vec![
            ("manifest.json", manifest_body),
            ("users.json", users),
            // The duplicate of the reserved name — the thing under test.
            ("manifest.json", b"{}".to_vec()),
        ];

        // Stored (uncompressed) entries laid out by hand: local headers +
        // bodies, then the central directory, then the EOCD.
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, body) in &entries {
            let crc = crc32(body);
            let offset = out.len() as u32;
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes()); // local header
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&0u16.to_le_bytes()); // stored
            out.extend_from_slice(&0u16.to_le_bytes()); // mtime
            out.extend_from_slice(&0x0021u16.to_le_bytes()); // mdate (1980-01-01)
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(body);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes()); // central header
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
            central.extend_from_slice(&20u16.to_le_bytes()); // version needed
            central.extend_from_slice(&0u16.to_le_bytes()); // flags
            central.extend_from_slice(&0u16.to_le_bytes()); // method
            central.extend_from_slice(&0u16.to_le_bytes()); // mtime
            central.extend_from_slice(&0x0021u16.to_le_bytes()); // mdate
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(body.len() as u32).to_le_bytes());
            central.extend_from_slice(&(body.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // extra len
            central.extend_from_slice(&0u16.to_le_bytes()); // comment len
            central.extend_from_slice(&0u16.to_le_bytes()); // disk number
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes()); // EOCD
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number
        out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len

        let hold = tempfile::tempdir().unwrap();
        let doubled = hold.path().join("handcrafted.zip");
        std::fs::write(&doubled, &out).unwrap();
        // Sanity: the archive really does open and parse as a ZIP — the
        // reader sees the duplicate and counts unique names …
        let zip = zip::ZipArchive::new(std::fs::File::open(&doubled).unwrap()).unwrap();
        assert!(zip.has_duplicate_names());
        assert_eq!(zip.len(), 2);
        // … and verification refuses it because of the duplicate name.
        let error = verify_zip(&doubled).expect_err("duplicate manifest.json entry");
        assert!(
            matches!(error, BackupError::Corrupt(ref message) if message.contains("duplicate")),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn backups_in_the_same_second_get_distinct_names() {
        let src = tempfile::tempdir().unwrap();
        let hold = tempfile::tempdir().unwrap();
        seed_data(src.path());
        let destination = hold.path().join("Backup");
        let now = Timestamp::now();
        let first = run_in(&destination, src.path(), "Tatu", now).unwrap();
        let second = run_in(&destination, src.path(), "Tatu", now).unwrap();
        assert_ne!(first.file_name, second.file_name);
        assert!(second.file_name.ends_with("-1.zip"));
    }

    #[test]
    fn backup_names_are_slugged_and_portable() {
        assert_eq!(
            company_slug("Capyabara Solutions Ltda"),
            "capyabarasolutionsltda"
        );
        assert_eq!(company_slug("  "), "tatutime");
        assert_eq!(company_slug("A/B:C"), "abc");
        assert_eq!(directory(Path::new("Data")), PathBuf::from("Backup"));
        assert_eq!(
            directory(Path::new("/tmp/install/Data")),
            PathBuf::from("/tmp/install/Backup")
        );
    }

    #[test]
    fn schedule_occurrences_follow_the_cadence() {
        let friday = CivilDate::new(2026, 10, 23).unwrap().at(10, 30, 0, 0);
        // Daily: today when the time has passed, yesterday before it.
        assert_eq!(
            last_occurrence(friday, Cadence::Daily, (2, 0)),
            CivilDate::new(2026, 10, 23).unwrap().at(2, 0, 0, 0)
        );
        let early = CivilDate::new(2026, 10, 23).unwrap().at(1, 0, 0, 0);
        assert_eq!(
            last_occurrence(early, Cadence::Daily, (2, 0)),
            CivilDate::new(2026, 10, 22).unwrap().at(2, 0, 0, 0)
        );
        // Weekly: Monday of this week, or the previous Monday before its time.
        assert_eq!(
            last_occurrence(friday, Cadence::Weekly, (2, 0)),
            CivilDate::new(2026, 10, 19).unwrap().at(2, 0, 0, 0)
        );
        let monday_early = CivilDate::new(2026, 10, 19).unwrap().at(1, 0, 0, 0);
        assert_eq!(
            last_occurrence(monday_early, Cadence::Weekly, (2, 0)),
            CivilDate::new(2026, 10, 12).unwrap().at(2, 0, 0, 0)
        );
        // Monthly: the 1st of this month, or the previous month's 1st.
        assert_eq!(
            last_occurrence(friday, Cadence::Monthly, (2, 0)),
            CivilDate::new(2026, 10, 1).unwrap().at(2, 0, 0, 0)
        );
        let first_early = CivilDate::new(2026, 10, 1).unwrap().at(1, 0, 0, 0);
        assert_eq!(
            last_occurrence(first_early, Cadence::Monthly, (2, 0)),
            CivilDate::new(2026, 9, 1).unwrap().at(2, 0, 0, 0)
        );
        // Next run is strictly after now.
        assert_eq!(
            next_occurrence(friday, Cadence::Daily, (2, 0)),
            CivilDate::new(2026, 10, 24).unwrap().at(2, 0, 0, 0)
        );
    }

    #[test]
    fn is_due_compares_the_last_backup_with_the_last_occurrence() {
        let now = Timestamp::now();
        assert!(is_due(now, Cadence::Daily, (2, 0), None));
        assert!(!is_due(now, Cadence::Daily, (2, 0), Some(now)));
        assert!(is_due(
            now,
            Cadence::Daily,
            (2, 0),
            Some(now - SignedDuration::from_hours(72))
        ));
    }

    /// New York springs forward on 2026-03-08: `02:00 → 03:00`, so the
    /// configured `02:30` does not exist that night. `.compatible()` resolves
    /// it to `03:30`, and before #509 every 60 s tick between 03:00 and 03:30
    /// answered "due" — thirty full archives, each holding the store's
    /// exclusive write lock. The scheduler owes exactly one archive per
    /// scheduled occurrence, gap or not.
    #[test]
    fn a_spring_forward_gap_fires_exactly_one_archive() {
        let zone = jiff::tz::db().get("America/New_York");
        if zone.is_err() {
            // No tz database on this machine: the gap cannot be constructed,
            // so there is nothing here to assert about it.
            return;
        }
        let zone = zone.unwrap();
        let at = |day: i8, hour: i8, minute: i8| -> Timestamp {
            let naive = CivilDate::new(2026, 3, day).unwrap().at(hour, minute, 0, 0);
            zone.clone()
                .to_ambiguous_zoned_datetime(naive)
                .compatible()
                .unwrap()
                .timestamp()
        };
        let previous = at(7, 2, 30); // yesterday's archive, so only 03-08 can fire

        // Inside the gap: the occurrence has not happened yet, so no archive.
        assert!(!is_due_in(
            &zone,
            at(8, 3, 5),
            Cadence::Daily,
            (2, 30),
            Some(previous)
        ));
        assert!(!is_due_in(
            &zone,
            at(8, 3, 29),
            Cadence::Daily,
            (2, 30),
            Some(previous)
        ));
        // At the gap end it fires once, and the rest of the day stays silent.
        assert!(is_due_in(
            &zone,
            at(8, 3, 31),
            Cadence::Daily,
            (2, 30),
            Some(previous)
        ));

        let mut archives = 0;
        let mut last: Option<Timestamp> = Some(previous);
        let end = at(8, 23, 59);
        let mut tick = at(8, 0, 0);
        while tick <= end {
            if is_due_in(&zone, tick, Cadence::Daily, (2, 30), last) {
                archives += 1;
                last = Some(tick);
            }
            tick += 60.seconds();
        }
        assert_eq!(archives, 1);

        // The next night exists again, and the cadence resumes normally.
        assert!(is_due_in(
            &zone,
            at(9, 2, 31),
            Cadence::Daily,
            (2, 30),
            Some(at(8, 3, 30))
        ));
    }

    /// The `<= now` half of the rule must not swallow an ordinary day: with
    /// the wall time real, the occurrence is in the past by construction, so
    /// the first tick past `02:30` is due exactly once.
    #[test]
    fn an_ordinary_day_still_fires_once_at_its_time() {
        let now = Timestamp::now();
        let today = now.to_zoned_datetime(TimeZone::system()).datetime();
        let occurrence = last_occurrence(today, Cadence::Daily, (2, 0));
        let at = local_to_utc(occurrence, TimeZone::system()).unwrap();
        assert!(is_due_in(
            &TimeZone::system(),
            at + 1.minutes(),
            Cadence::Daily,
            (2, 0),
            None
        ));
        assert!(!is_due_in(
            &TimeZone::system(),
            at + 2.minutes(),
            Cadence::Daily,
            (2, 0),
            Some(at + 1.minutes())
        ));
    }

    /// `local_to_utc` only errors for a civil time the zone cannot represent
    /// at all (a DST gap is shifted forward instead), so the unresolvable-slot
    /// arms of #509 are pinned at the decision helper: a skipped slot must
    /// still back up — once a day, not every minute — and the admin payload
    /// must still name a next date.
    #[test]
    fn an_unresolvable_slot_still_backs_up_once_a_day() {
        let now = Timestamp::now();
        // Nothing resolved, nothing archived yet: the first tick runs.
        assert!(is_due_for(None, None, now));
        // 23 h after the last archive is the ceiling for a skipped slot: at
        // most one run per day, never one per minute.
        assert!(is_due_for(None, Some(now - 24.hours()), now));
        assert!(
            is_due_for(None, Some(now - 23.hours()), now),
            "the boundary is inclusive"
        );
        assert!(!is_due_for(None, Some(now - 22.hours()), now));
        assert!(!is_due_for(None, Some(now - 60.minutes()), now));
        // A resolved slot keeps its own rules: due once it has happened, and
        // once only — including when the gap pushed it past `now`.
        let at = now - 60.minutes();
        assert!(is_due_for(Some(at), None, now));
        assert!(is_due_for(Some(at), Some(at - 24.hours()), now));
        assert!(!is_due_for(Some(at), Some(at), now));
        assert!(!is_due_for(
            Some(now + 30.minutes()),
            Some(now - 24.hours()),
            now
        ));
    }

    #[test]
    fn the_next_run_fallback_names_the_next_day() {
        let now = Timestamp::now();
        let at = now + 2.hours();
        assert_eq!(next_run_at(Some(at), now), at);
        assert_eq!(next_run_at(None, now), now + 24.hours());
    }

    #[test]
    fn scheduled_job_reads_live_config_and_writes_one_archive() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("config.json"),
            r#"{"backup_enabled": true, "backup_cadence": "daily", "backup_time": "02:00"}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("org_profile.json"),
            r#"{"name": "Capyabara Solutions Ltda"}"#,
        )
        .unwrap();
        let cfg = AppConfig::load(&root).unwrap();
        let audit = Arc::new(crate::audit::AuditLog::new(&root));
        let env: EnvLookup = Arc::new(|_| None);
        let job = BackupJob::new(
            root.clone(),
            Arc::new(Mutex::new(Arc::new(cfg))),
            env,
            audit,
        );

        job.run(Timestamp::now());
        let files = list_backups_in(&dir.path().join("Backup")).unwrap();
        assert_eq!(files.len(), 1, "the enabled job writes one archive");
        assert!(
            files[0]
                .file_name
                .contains("_tatutime-backup_capyabarasolutionsltda.zip"),
            "unexpected name: {}",
            files[0].file_name
        );

        // Disabling the knob stops the job: a later tick writes nothing.
        std::fs::write(
            root.join("config.json"),
            r#"{"backup_enabled": false, "backup_cadence": "daily", "backup_time": "02:00"}"#,
        )
        .unwrap();
        let disabled = AppConfig::load(&root).unwrap();
        let job = BackupJob::new(
            root,
            Arc::new(Mutex::new(Arc::new(disabled))),
            Arc::new(|_| None),
            Arc::new(crate::audit::AuditLog::new(dir.path())),
        );
        job.run(Timestamp::now() + (1).minutes());
        assert_eq!(
            list_backups_in(&dir.path().join("Backup")).unwrap().len(),
            1
        );
    }
}
