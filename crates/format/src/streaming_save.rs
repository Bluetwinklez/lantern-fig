// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Streaming atomic `.figcraft` file writer with pass-through lazy image copying (#1313).
//!
//! Writes the archive straight to a uniquely named sibling staging file through a buffered
//! `lantern_zip::Writer<BufWriter<File>>`, streaming each lazy image member chunk-by-chunk from its
//! backing store instead of holding the full archive or all images in memory. On completion, the
//! staging file is synced, closed and atomically renamed into place (releasing any matching backing
//! store's read handle across the rename so in-place saves succeed on Windows too).

#![cfg(not(target_arch = "wasm32"))]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lantern_fig_doc::{Document, ImageData, ImageLoader};

use crate::{Branch, Carried, FormatError, RecoveryOrigin, Version, io_err, version_store};

static STREAM_STAGING: AtomicU64 = AtomicU64::new(0);

const STAGING_PREFIX: &str = ".lantern-fig-tmp-";

/// How long a staging file may sit untouched before it counts as left behind by a save that died.
const STALE_STAGING: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Remove the staging files in `dir` that a save killed half way left behind: named like ours, of
/// another process, and not touched for a day. Returns how many it removed. A live save keeps
/// writing to its file, so its modified time is recent and it is never taken.
pub fn sweep_stale_staging(dir: &Path) -> usize {
    sweep_staging_older_than(dir, STALE_STAGING)
}

fn sweep_staging_older_than(dir: &Path, age: std::time::Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let own = format!("{STAGING_PREFIX}{}-", std::process::id());
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(STAGING_PREFIX) || name.starts_with(&own) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
        let old = meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|e| e >= age);
        if meta.is_file() && old && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Sweep `dir` once per process, the first time a save stages a file there.
fn sweep_once(dir: &Path) {
    static DONE: std::sync::Mutex<BTreeSet<PathBuf>> = std::sync::Mutex::new(BTreeSet::new());
    let first = DONE.lock().map(|mut d| d.insert(dir.to_path_buf())).unwrap_or(false);
    if first {
        sweep_stale_staging(dir);
    }
}

/// The image written under each key for `(doc, versions, branches, published)`: the first one
/// in the order [`save_file_with_history`] writes them.
pub fn collect_live_images(doc: &Document, versions: &[Version], branches: &[Branch]) -> BTreeMap<String, ImageData> {
    collect_live_images_carrying(doc, versions, branches, &Carried::default())
}

/// [`collect_live_images`] for [`save_file_carrying`], with the images what is `carried` uses.
pub fn collect_live_images_carrying(doc: &Document, versions: &[Version], branches: &[Branch], carried: &Carried) -> BTreeMap<String, ImageData> {
    let mut keys = BTreeMap::new();
    let branch_images = branches.iter().flat_map(|b| [&b.base.images, &b.head.images].into_iter().chain(b.versions.iter().map(Version::images)));
    for (hash, img) in std::iter::once(&doc.images).chain(versions.iter().map(Version::images)).chain(branch_images).flatten() {
        keys.entry(hash.clone()).or_insert_with(|| img.clone());
    }
    if let Some(lib) = &doc.published {
        for (hash, img) in &lib.doc.images {
            if ImageData::is_valid_key(hash) {
                keys.entry(hash.clone()).or_insert_with(|| img.clone());
            }
        }
    }
    let live_branches: BTreeSet<&str> = branches.iter().map(|b| b.id.as_str()).collect();
    for (hash, img) in carried.images_to_write(&live_branches, doc.published.is_some()) {
        if ImageData::is_valid_key(hash) {
            keys.entry(hash.clone()).or_insert_with(|| img.clone());
        }
    }
    keys
}

/// Find any distinct lazy image loaders referenced by `(doc, versions, branches)` plus `extra`
/// whose backing file is the same file as `dest`.
fn matching_backing_stores(
    dest: &Path,
    doc: &Document,
    (versions, branches, carried): (&[Version], &[Branch], &Carried),
    extra: &[Arc<dyn ImageLoader>],
) -> Vec<Arc<dyn ImageLoader>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut consider = |loader: &Arc<dyn ImageLoader>| {
        if !seen.insert(loader.store_id()) {
            return;
        }
        if let Some(src) = loader.source_path()
            && is_same_dest(src, dest)
        {
            out.push(Arc::clone(loader));
        }
    };
    let branch_images = branches.iter().flat_map(|b| [&b.base.images, &b.head.images].into_iter().chain(b.versions.iter().map(Version::images)));
    for (_, img) in std::iter::once(&doc.images).chain(versions.iter().map(Version::images)).chain(branch_images).flatten() {
        if let Some(loader) = img.loader() {
            consider(loader);
        }
    }
    for img in carried.all_images() {
        if let Some(loader) = img.loader() {
            consider(loader);
        }
    }
    if let Some(lib) = &doc.published {
        for img in lib.doc.images.values() {
            if let Some(loader) = img.loader() {
                consider(loader);
            }
        }
    }
    for loader in extra {
        consider(loader);
    }
    out
}

fn is_same_dest(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Create an exclusive uniquely named sibling staging file in the same directory as `path`
/// using a short independent name so long destination filenames never exceed `NAME_MAX`.
fn create_staging(path: &Path, private: bool) -> std::io::Result<(PathBuf, File)> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    sweep_once(dir);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    for _ in 0..8 {
        let name = format!("{STAGING_PREFIX}{}-{}", std::process::id(), STREAM_STAGING.fetch_add(1, Ordering::Relaxed));
        let mut tmp = dir.join(name);
        if private {
            // Recovery removes unfinished staging files at the next start.
            tmp.set_extension("tmp");
        }
        match options.open(&tmp) {
            Ok(file) => {
                if !private && let Ok(old) = std::fs::metadata(path) {
                    let _ = file.set_permissions(old.permissions());
                }
                return Ok((tmp, file));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free staging name next to the file"))
}

/// Write a `.figcraft` archive with history and branches through a staging file beside the
/// resolved destination. Image members are streamed without buffering the archive in memory.
/// `before_replace` runs once the archive is written, right before the atomic rename. An error
/// leaves the destination alone. The return value (a lock) is held through the rename.
/// Returns the final archive size in bytes.
pub fn save_file_with_history<Held>(
    doc: &Document,
    path: &Path,
    thumbnail_png: Option<&[u8]>,
    versions: &[Version],
    branches: &[Branch],
    extra_stores: &[Arc<dyn ImageLoader>],
    before_replace: impl FnOnce() -> Result<Held, FormatError>,
) -> Result<u64, FormatError> {
    save_file_carrying(doc, path, thumbnail_png, versions, branches, &Carried::default(), extra_stores, false, before_replace)
}

/// [`save_file_with_history`] also writing back, unchanged, what the file held that wasn't loaded
/// ([`crate::Loaded::carried`]); what it copies from its source file is read before `path` is
/// replaced. Fails, leaving `path` alone, when that can't be copied.
#[allow(clippy::too_many_arguments)]
pub fn save_file_carrying<Held>(
    doc: &Document,
    path: &Path,
    thumbnail_png: Option<&[u8]>,
    versions: &[Version],
    branches: &[Branch],
    carried: &Carried,
    extra_stores: &[Arc<dyn ImageLoader>],
    create_only: bool,
    before_replace: impl FnOnce() -> Result<Held, FormatError>,
) -> Result<u64, FormatError> {
    // A create-only save must fail if the requested name is occupied, even by a symlink.
    let destination = if create_only {
        std::borrow::Cow::Borrowed(path)
    } else {
        crate::resolve_save_destination(path).map_err(|e| FormatError::Io(format!("{}: {e}", path.display())))?
    };
    save_file_carrying_resolved(doc, &destination, thumbnail_png, versions, branches, carried, extra_stores, create_only, before_replace)
}

/// Like [`save_file_carrying`], using the destination already resolved by the caller's file-access
/// policy so staging and replacement use the path the caller checked.
#[allow(clippy::too_many_arguments)]
pub fn save_file_carrying_resolved<Held>(
    doc: &Document,
    path: &Path,
    thumbnail_png: Option<&[u8]>,
    versions: &[Version],
    branches: &[Branch],
    carried: &Carried,
    extra_stores: &[Arc<dyn ImageLoader>],
    create_only: bool,
    before_replace: impl FnOnce() -> Result<Held, FormatError>,
) -> Result<u64, FormatError> {
    save_file_inner(doc, path, thumbnail_png, (versions, branches, carried), extra_stores, before_replace, false, create_only, None)
}

/// Stream a recovery archive with owner-only access on Unix from the first byte.
pub fn save_file_private(
    doc: &Document,
    path: &Path,
    versions: &[Version],
    branches: &[Branch],
    carried: &Carried,
    origin: Option<&RecoveryOrigin>,
) -> Result<u64, FormatError> {
    let destination = crate::resolve_save_destination(path).map_err(|e| FormatError::Io(format!("{}: {e}", path.display())))?;
    save_file_inner(doc, &destination, None, (versions, branches, carried), &[], || Ok(()), true, false, origin)
}

#[allow(clippy::too_many_arguments)]
fn save_file_inner<Held>(
    doc: &Document,
    path: &Path,
    thumbnail_png: Option<&[u8]>,
    (versions, branches, carried): (&[Version], &[Branch], &Carried),
    extra_stores: &[Arc<dyn ImageLoader>],
    before_replace: impl FnOnce() -> Result<Held, FormatError>,
    private: bool,
    create_only: bool,
    origin: Option<&RecoveryOrigin>,
) -> Result<u64, FormatError> {
    let (tmp, file) = create_staging(path, private).map_err(|e| FormatError::Io(format!("{}: {e}", path.display())))?;
    let write_result = (|| -> Result<u64, FormatError> {
        #[cfg(unix)]
        if private {
            file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600)).map_err(io_err)?;
        }
        let mut z = zip::ZipWriter::new(BufWriter::with_capacity(256 * 1024, file));
        version_store::write_archive(&mut z, doc, thumbnail_png, versions, branches, carried)?;
        if let Some(origin) = origin {
            let bytes = serde_json::to_vec(origin).map_err(|e| FormatError::Corrupt(e.to_string()))?;
            if bytes.len() as u64 > crate::MAX_RECOVERY_ORIGIN_BYTES {
                return Err(FormatError::Corrupt("recovery origin is too large".into()));
            }
            version_store::write_deflated_bytes(&mut z, crate::RECOVERY_ORIGIN_MEMBER, &bytes)?;
        }
        let mut buf = z.finish().map_err(io_err)?;
        buf.flush().map_err(io_err)?;
        let file = buf.into_inner().map_err(|e| io_err(e.into_error()))?;
        let len = file.metadata().map_err(io_err)?.len();
        file.sync_all().map_err(io_err)?;
        drop(file);
        Ok(len)
    })()
    .and_then(|len| before_replace().map(|held| (len, held)));

    let (written_bytes, _held) = match write_result {
        Ok(written) => written,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };

    // If saving over a file currently backing one or more ZipImageStores, coordinate the rename
    // through the backing store so its open read handle is dropped before rename (Windows safety)
    // and reopened on the new archive afterwards.
    let stores = if create_only { Vec::new() } else { matching_backing_stores(path, doc, (versions, branches, carried), extra_stores) };
    if create_only {
        // Creating a link to the finished sibling is atomic and fails if a file appeared while writing.
        let linked = std::fs::hard_link(&tmp, path);
        let _ = std::fs::remove_file(&tmp);
        linked.map_err(|e| FormatError::Io(format!("{}: {e}", path.display())))?;
    } else if let Some((primary, others)) = stores.split_first() {
        #[cfg(windows)]
        for other in others {
            other.release_backing_handle();
        }
        let swapped = primary.replace_backing_file(&tmp, path);
        #[cfg(windows)]
        for other in others {
            other.reopen_backing_file(path);
        }
        #[cfg(not(windows))]
        if swapped.is_ok() {
            for other in others {
                other.reopen_backing_file(path);
            }
        }
        if let Err(e) = swapped {
            let _ = std::fs::remove_file(&tmp);
            return Err(FormatError::Io(format!("{}: {e}", path.display())));
        }
    } else if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(FormatError::Io(format!("{}: {e}", path.display())));
    }
    #[cfg(unix)]
    crate::sync_parent_directory(path);
    Ok(written_bytes)
}

#[cfg(test)]
mod sweep_tests {
    use super::*;

    #[test]
    fn only_old_staging_files_of_other_processes_are_swept() {
        let dir = std::env::temp_dir().join(format!("lfig-sweep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 24 * 60 * 60);
        let dead = dir.join(format!("{STAGING_PREFIX}1-0"));
        let mine = dir.join(format!("{STAGING_PREFIX}{}-0", std::process::id()));
        let fresh = dir.join(format!("{STAGING_PREFIX}2-0"));
        let other = dir.join("notes.txt");
        for p in [&dead, &mine, &fresh, &other] {
            std::fs::write(p, b"x").unwrap();
        }
        for p in [&dead, &mine, &other] {
            std::fs::File::options().write(true).open(p).unwrap().set_modified(old).unwrap();
        }
        assert_eq!(sweep_stale_staging(&dir), 1);
        assert!(!dead.exists());
        assert!(mine.exists() && fresh.exists() && other.exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
