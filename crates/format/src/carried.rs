// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Members of a native archive that were not loaded and are written back unchanged on save.
//!
//! Versions, branches and a published library can be left out on open: past the version or branch
//! count, past the history's byte budget or the archive-wide unpack limit, or because they could
//! not be read. They are still the file's content, so saving must not delete them. [`Carried`]
//! remembers each one (its raw ZIP members and its index entry) and every save copies the members
//! into the new archive byte for byte, without inflating them, and lists them in the rewritten
//! indexes after the loaded entries. A file read from disk keeps only each member's checksum and
//! size: the save copies it from that file again (and refuses to save when it changed meanwhile).
//! A file read from bytes keeps each member compressed in memory.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Seek, Write};
use std::path::PathBuf;
use std::sync::Arc;

use lantern_fig_doc::ImageData;
use zip::{ZipArchive, ZipWriter};

use crate::{FormatError, NativeBranchEntry, NativeVersionEntry, io_err};

/// The prefix of a published library's members.
const LIBRARY_PREFIX: &str = "library/";

/// One raw member as it was in the source archive.
#[derive(Clone, Debug)]
struct RawMember {
    crc32: u32,
    compressed: u64,
    /// The member as a single-entry archive (a file read from bytes); `None`: copied from
    /// [`Carried::source`] when saved.
    data: Option<Arc<Vec<u8>>>,
}

/// A branch left out on open, with all of its members (`branches/<id>/...`).
#[derive(Clone, Debug)]
struct CarriedBranch {
    entry: NativeBranchEntry,
    members: Vec<String>,
    images: BTreeSet<String>,
}

/// What a file holds that wasn't loaded, kept so that saving it writes it back unchanged.
#[derive(Clone, Debug, Default)]
pub struct Carried {
    /// The file the members are copied from when saved (`None`: they are held in memory).
    source: Option<PathBuf>,
    /// The archive held content we could neither load nor retain.
    blocked: Option<String>,
    members: BTreeMap<String, RawMember>,
    /// Versions of the file (`versions/<id>.json`), in index order.
    versions: Vec<NativeVersionEntry>,
    /// Versions of a loaded branch (branch id, entry; `branches/<branch>/versions/<id>.json`).
    branch_versions: Vec<(String, NativeVersionEntry)>,
    branches: Vec<CarriedBranch>,
    /// The members of the published library (`library/...`) when it wasn't loaded.
    library: Vec<String>,
    /// The images the carried entries use, by hash.
    images: BTreeMap<String, ImageData>,
}

impl Carried {
    pub(crate) fn new(source: Option<PathBuf>) -> Self {
        Self { source, ..Self::default() }
    }

    /// Nothing was left out on open.
    pub fn is_empty(&self) -> bool {
        self.blocked.is_none() && self.versions.is_empty() && self.branch_versions.is_empty() && self.branches.is_empty() && self.library.is_empty()
    }

    /// Versions of the file kept unloaded (the ones in branches not counted).
    pub fn version_count(&self) -> usize {
        self.versions.len()
    }

    /// Branches kept unloaded.
    pub fn branch_count(&self) -> usize {
        self.branches.len()
    }

    /// Whether the published library was left unloaded.
    pub fn has_unloaded_library(&self) -> bool {
        !self.library.is_empty()
    }

    pub(crate) fn block_save(&mut self, member: &str) {
        if self.blocked.is_none() {
            self.blocked = Some(member.to_owned());
        }
    }

    pub(crate) fn check_save(&self) -> Result<(), FormatError> {
        match &self.blocked {
            Some(member) => Err(FormatError::Io(format!("{member} wasn't loaded and couldn't be copied; nothing was saved"))),
            None => Ok(()),
        }
    }

    /// Use the newly saved archive for later copies, dropping entries explicitly replaced or removed.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn saved_to(&mut self, path: PathBuf, branches: &[crate::Branch], published: bool) {
        if self.source.is_some() {
            self.source = Some(path);
        }
        self.branch_versions.retain(|(id, _)| branches.iter().any(|b| &b.id == id));
        if published {
            self.library.clear();
        }
    }

    /// Whether a version of the file or of a branch kept unloaded has id `id` (new ids avoid them).
    pub fn has_version_id(&self, id: &str) -> bool {
        self.versions.iter().any(|e| e.id == id) || self.branch_versions.iter().any(|(_, e)| e.id == id)
    }

    /// Whether a branch kept unloaded has id `id` (new branch ids avoid them).
    pub fn has_branch_id(&self, id: &str) -> bool {
        self.branches.iter().any(|b| b.entry.id == id)
    }

    /// Remember member `name` of `raw`; false (nothing kept) when it isn't there or can't be copied.
    fn keep_member<R: Read + Seek>(&mut self, raw: &mut ZipArchive<R>, name: &str) -> bool {
        if self.members.contains_key(name) {
            return true;
        }
        let Ok(entry) = raw.by_name_raw(name.as_bytes()) else { return false };
        let (crc32, compressed) = (entry.crc32(), entry.compressed_size());
        let data = if self.source.is_some() {
            None
        } else {
            let mut cursor = Cursor::new(Vec::with_capacity(usize::try_from(compressed).unwrap_or(0).saturating_add(256)));
            {
                let mut writer = ZipWriter::new(&mut cursor);
                if writer.raw_copy_file_rename(entry, name).is_err() || writer.finish().is_err() {
                    return false;
                }
            }
            Some(Arc::new(cursor.into_inner()))
        };
        self.members.insert(name.to_owned(), RawMember { crc32, compressed, data });
        true
    }

    /// Keep the version `entry` stored under `dir` (`versions`, or `branches/<branch>/versions` with
    /// `branch`); false when its snapshot isn't in the archive.
    pub(crate) fn keep_version<R: Read + Seek>(
        &mut self,
        raw: &mut ZipArchive<R>,
        dir: &str,
        branch: Option<&str>,
        entry: NativeVersionEntry,
    ) -> bool {
        if !self.keep_member(raw, &format!("{dir}/{}.json", entry.id)) {
            return false;
        }
        match branch {
            Some(b) => self.branch_versions.push((b.to_owned(), entry)),
            None => self.versions.push(entry),
        }
        true
    }

    /// Keep branch `entry` with every member under `branches/<id>/`.
    pub(crate) fn keep_branch<R: Read + Seek>(&mut self, raw: &mut ZipArchive<R>, entry: NativeBranchEntry) -> bool {
        let prefix = format!("branches/{}/", entry.id);
        let members: Vec<String> = raw.file_names().filter_map(Result::ok).filter(|n| n.starts_with(&prefix)).map(|n| n.into_owned()).collect();
        if members.is_empty() {
            return false;
        }
        let mut images: BTreeSet<String> = entry.base_images.iter().chain(&entry.head_images).cloned().collect();
        // Images of the branch's own versions, as its version index lists them.
        let index = format!("{prefix}versions/index.json");
        if members.contains(&index) {
            let Ok(mut f) = raw.by_name(&index) else { return false };
            let mut bytes = Vec::new();
            let read = (&mut f).take(crate::MAX_VERSION_INDEX.saturating_add(1)).read_to_end(&mut bytes);
            if read.is_err() || bytes.len() as u64 > crate::MAX_VERSION_INDEX {
                return false;
            }
            let Ok(listed) = lantern_lantern_fig_format::read_version_index(&bytes) else { return false };
            images.extend(listed.versions.into_iter().flat_map(|v| v.images));
        }
        for name in &members {
            if !self.keep_member(raw, name) {
                return false;
            }
        }
        self.branches.push(CarriedBranch { entry, members, images });
        true
    }

    /// Keep every member of the published library (it couldn't be loaded).
    pub(crate) fn keep_library<R: Read + Seek>(&mut self, raw: &mut ZipArchive<R>) -> bool {
        let members: Vec<String> =
            raw.file_names().filter_map(Result::ok).filter(|n| n.starts_with(LIBRARY_PREFIX)).map(|n| n.into_owned()).collect();
        for name in members {
            if !self.keep_member(raw, &name) {
                return false;
            }
            self.library.push(name);
        }
        self.has_unloaded_library()
    }

    /// The images the carried versions and branches use (not the library's, which may be any).
    pub(crate) fn history_images(&self) -> impl Iterator<Item = &String> {
        self.versions
            .iter()
            .chain(self.branch_versions.iter().map(|(_, e)| e))
            .flat_map(|e| e.images.iter())
            .chain(self.branches.iter().flat_map(|b| b.images.iter()))
    }

    /// Take the images the carried entries use from `images` (what the file's `images/` held). A
    /// library that wasn't read may use any of them, so it keeps them all.
    pub(crate) fn bind_images(&mut self, images: &BTreeMap<String, ImageData>) {
        if self.is_empty() {
            return;
        }
        self.images = if self.library.is_empty() {
            let used: BTreeSet<&String> = self.history_images().collect();
            images.iter().filter(|(h, _)| used.contains(h)).map(|(h, i)| (h.clone(), i.clone())).collect()
        } else {
            images.clone()
        };
    }

    /// The images to write for what is written of this: versions of branches that are gone and a
    /// library replaced by a new one are not.
    pub(crate) fn images_to_write<'a>(&'a self, live_branches: &BTreeSet<&str>, published: bool) -> Vec<(&'a String, &'a ImageData)> {
        if !self.library.is_empty() && !published {
            return self.images.iter().collect();
        }
        let used: BTreeSet<&String> = self
            .versions
            .iter()
            .chain(self.branch_versions.iter().filter(|(b, _)| live_branches.contains(b.as_str())).map(|(_, e)| e))
            .flat_map(|e| e.images.iter())
            .chain(self.branches.iter().flat_map(|b| b.images.iter()))
            .collect();
        self.images.iter().filter(|(h, _)| used.contains(h)).collect()
    }

    /// Every image the carried entries may use.
    pub(crate) fn all_images(&self) -> impl Iterator<Item = &ImageData> {
        self.images.values()
    }

    pub(crate) fn versions(&self) -> impl Iterator<Item = &NativeVersionEntry> {
        self.versions.iter()
    }

    pub(crate) fn versions_of_branch<'a>(&'a self, branch: &'a str) -> impl Iterator<Item = &'a NativeVersionEntry> {
        self.branch_versions.iter().filter(move |(b, _)| b == branch).map(|(_, e)| e)
    }

    pub(crate) fn has_branches(&self) -> bool {
        !self.branches.is_empty()
    }

    /// The carried branches' index entries and member names.
    pub(crate) fn branches(&self) -> impl Iterator<Item = (&NativeBranchEntry, &[String])> {
        self.branches.iter().map(|b| (&b.entry, b.members.as_slice()))
    }

    pub(crate) fn library_members(&self) -> &[String] {
        &self.library
    }

    /// A copier of this one's members into an archive being written.
    pub(crate) fn copier(&self) -> Copier<'_> {
        Copier { carried: self, source: None }
    }
}

/// Copies carried members into an archive being written; the source file is opened on first use
/// and closed when the copier is dropped (before the new archive replaces any file).
pub(crate) struct Copier<'a> {
    carried: &'a Carried,
    source: Option<ZipArchive<std::fs::File>>,
}

impl Copier<'_> {
    /// Copy carried member `name` into `writer` under the same name, byte for byte.
    pub(crate) fn copy<W: Write + Seek>(&mut self, writer: &mut ZipWriter<W>, name: &str) -> Result<(), FormatError> {
        let member = self.carried.members.get(name).ok_or_else(|| FormatError::Io(format!("{name}: not kept from the file it was opened from")))?;
        if let Some(data) = &member.data {
            let mut archive = ZipArchive::new(Cursor::new(data.as_slice())).map_err(io_err)?;
            let entry = archive.by_index_raw(0).map_err(io_err)?;
            return writer.raw_copy_file_rename(entry, name).map_err(io_err);
        }
        let changed = |why: String| {
            FormatError::Io(format!(
                "{name} wasn't loaded and couldn't be copied from the file it was opened from ({why}); saving would delete it, so nothing was saved"
            ))
        };
        if self.source.is_none() {
            let path = self.carried.source.as_ref().ok_or_else(|| changed("no source file".to_string()))?;
            let file = std::fs::File::open(path).map_err(|e| changed(e.to_string()))?;
            self.source = Some(ZipArchive::new(file).map_err(|e| changed(e.to_string()))?);
        }
        let Some(source) = self.source.as_mut() else { return Err(changed("no source file".to_string())) };
        let entry = source.by_name_raw(name.as_bytes()).map_err(|e| changed(e.to_string()))?;
        if entry.crc32() != member.crc32 || entry.compressed_size() != member.compressed {
            return Err(changed("the file changed since it was opened".to_string()));
        }
        writer.raw_copy_file_rename(entry, name).map_err(io_err)
    }
}
