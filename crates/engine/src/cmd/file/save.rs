// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use std::path::Path;

use super::load::{ext, file_stem};
#[cfg(target_arch = "wasm32")]
use super::load::write;
use super::open::remember;
use super::*;

/// Thumbnail PNG of the chosen frame, or the first page's content (file browsers / home screen).
pub fn thumbnail(doc: &Document) -> Option<Vec<u8>> {
    let render = |page, b: lantern_fig_geom::Rect, solo| {
        let scale = (400.0 / b.width().max(b.height()).max(1.0)).min(2.0);
        let view = lantern_fig_render::View {
            origin: (b.x0, b.y0),
            scale,
            width: (b.width() * scale).ceil().max(1.0) as u32,
            height: (b.height() * scale).ceil().max(1.0) as u32,
        };
        let opts = lantern_fig_render::Options { solo, ..Default::default() };
        let pix = lantern_fig_render::render_view(doc, page, &view, &opts)?;
        lantern_fig_render::encode_png(&pix).ok()
    };
    doc.ids()
        .find_map(|id| {
            let n = doc.node(id)?;
            if !n.kind.is_frame_like() || n.plugin_data.get("figcraft.thumbnail").map(String::as_str) != Some("true") {
                return None;
            }
            // Hidden library-store pages are not document pages.
            let page = doc.page_of(id).filter(|p| doc.pages.contains(p))?;
            let b = lantern_fig_render::export_bounds(doc, id)?;
            if ![b.x0, b.y0, b.x1, b.y1, b.width(), b.height()].into_iter().all(f64::is_finite) || b.width() <= 0.0 || b.height() <= 0.0 {
                return None;
            }
            render(page, b, Some(id))
        })
        .or_else(|| {
            let page = doc.first_page()?;
            render(page, doc.page_content_bounds(page)?, None)
        })
}

/// The `.figcraft` file for a document: content, thumbnail and version history.
pub fn file_bytes(ds: &DocState) -> Result<Vec<u8>> {
    FileSnapshot::of(ds).encode()
}

/// [`file_bytes`] for the file at `path` (library links are stored relative to its folder too).
pub fn file_bytes_at(ds: &DocState, path: &str) -> Result<Vec<u8>> {
    FileSnapshot::of(ds).encode_at(Some(path))
}

/// A document's file as it is at one moment, so the slow part of saving it (the thumbnail and the
/// encoding) can run on another thread while editing goes on: [`encode`](Self::encode) there, then
/// [`save`](Self::save) the bytes back on the session's thread.
pub struct FileSnapshot {
    uid: u64,
    path: Option<String>,
    revision: u64,
    doc: Arc<Document>,
    /// The document as last saved when the snapshot was taken: another save since makes it stale.
    saved: Arc<Document>,
    page: NodeId,
    versions: Vec<Version>,
    branches: Vec<lantern_fig_format::Branch>,
    /// What the file holds that wasn't loaded: written back unchanged.
    carried: lantern_fig_format::Carried,
}

impl FileSnapshot {
    pub fn of(ds: &DocState) -> Self {
        Self {
            uid: ds.uid,
            path: ds.path.clone(),
            revision: ds.revision,
            doc: ds.doc.clone(),
            saved: ds.saved_doc.clone(),
            page: ds.page,
            versions: ds.versions.clone(),
            branches: ds.branches.clone(),
            carried: ds.carried.clone(),
        }
    }

    /// The file's bytes: content, thumbnail and version history.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.encode_at(self.path.as_deref())
    }

    /// [`encode`](Self::encode) for the file at `path`: library links also say where their
    /// files are from its folder.
    fn encode_at(&self, path: Option<&str>) -> Result<Vec<u8>> {
        let (doc, thumb) = self.prepared(path);
        lantern_fig_format::save_bytes_carrying(&doc, thumb.as_deref(), &self.versions, &self.branches, &self.carried)
            .map_err(|e| EngineError::Other(e.to_string()))
    }

    /// The document as written to the file at `path` (it opens on its opening page, library links
    /// relative to its folder, the faces its text is set in recorded) and its thumbnail.
    fn prepared(&self, path: Option<&str>) -> (Document, Option<Vec<u8>>) {
        let mut doc = (*self.doc).clone();
        let opening = doc.pages.iter().copied().find(|&p| matches!(doc.get(p).map(|n| &n.kind), Ok(NodeKind::Page { opening: true, .. })));
        doc.current_page = Some(opening.unwrap_or(self.page));
        if let Some(path) = path {
            crate::library::relate_links(&mut doc, path);
        }
        crate::fonts::record(&mut doc);
        let thumb = thumbnail(&doc);
        (doc, thumb)
    }

    /// Write `bytes` (this snapshot's [`encode`](Self::encode)) to the document's file: it is saved
    /// as of the snapshot, and edits since stay unsaved. False (nothing written) when the document
    /// was closed, saved, reverted or given another path since: the bytes are out of date.
    pub fn save(self, s: &mut Session, bytes: &[u8]) -> Result<bool> {
        let Some(ds) = self.tab(s) else {
            return Ok(false);
        };
        let path = self.path.as_deref().ok_or(EngineError::NoDocument)?;
        refuse_dropping_images(ds, path)?;
        refuse_unconfirmed_repair(ds, path, false)?;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let target = crate::file_access::resolve_save_path(Path::new(path))?;
            let _lock = crate::file_access::lock_save_destination(&target)?;
            refuse_overwriting_changes(ds.on_disk.as_ref(), &target)?;
            crate::file_access::write_resolved(&target, bytes).map_err(|e| EngineError::Other(format!("{path}: {e}")))?;
            ds.note_disk_save(crate::file_access::stamp(&target).ok());
        }
        #[cfg(target_arch = "wasm32")]
        {
            refuse_overwriting_changes(ds.on_disk.as_ref(), path)?;
            write(path, bytes)?;
            ds.note_disk_save(crate::library::stat(path).ok());
        }
        Ok(self.saved_as_of(s))
    }

    /// `out`, the result of saving this snapshot, with a warning when the file couldn't record
    /// every font its text uses ([`crate::fonts::records_every_font`]).
    pub fn with_font_warning(&self, out: Value) -> Value {
        with_font_warning(&self.doc, out)
    }

    /// The bytes of this snapshot reached their destination some time after it was taken (a page
    /// hosting the browser build confirmed it stored them): the file is saved as of the snapshot,
    /// and edits made since stay unsaved, as [`save`](Self::save) leaves them. False (nothing
    /// changes) when the tab was closed, saved, reverted or given another path since.
    pub fn delivered(self, s: &mut Session) -> bool {
        self.saved_as_of(s)
    }

    /// The tab this snapshot was taken of, unless it was closed, saved, reverted or given another
    /// path since.
    fn tab<'a>(&self, s: &'a mut Session) -> Option<&'a mut DocState> {
        s.docs.iter_mut().find(|d| d.uid == self.uid && d.path == self.path && Arc::ptr_eq(&d.saved_doc, &self.saved))
    }

    /// Mark the tab (and its branch tabs) saved as of this snapshot; false when [`tab`](Self::tab)
    /// finds none.
    ///
    /// A branch tab can be edited while the file is written, so each is saved only as of its branch
    /// in the snapshot: [`branch_tabs_saved`] would lose those edits. Its `versions_changed` stays,
    /// as [`crate::branches::sync`] clears it once its versions are in the branch.
    fn saved_as_of(self, s: &mut Session) -> bool {
        let Some(ds) = self.tab(s) else { return false };
        // The history or branches may have changed since: then they still count as unsaved.
        if ds.revision == self.revision {
            ds.versions_changed = false;
        }
        ds.saved_doc = self.doc;
        ds.revision += 1;
        for tab in &mut s.docs {
            let Some((_, id)) = tab.branch_of.as_ref().filter(|(main, _)| *main == self.uid) else { continue };
            if let Some(branch) = self.branches.iter().find(|b| b.id == *id) {
                tab.saved_doc = branch.head.clone();
            }
        }
        true
    }
}

fn refuse_dropping_images(ds: &DocState, path: &str) -> Result<()> {
    match ds.images_lost_saving_to(path) {
        Some(count) => Err(EngineError::Other(format!(
            "{} wasn't saved: {count} of its images weren't loaded (together they pass what Lantern Fig reads from one file), and saving over it would delete them. Save it under another name; this file keeps them.",
            file_stem(path)
        ))),
        None => Ok(()),
    }
}

fn refuse_unconfirmed_repair(ds: &DocState, path: &str, confirmed: bool) -> Result<()> {
    if !confirmed && ds.replaces_repaired_file(path) {
        return Err(EngineError::Other(format!(
            "{} was repaired when opened. Save under another name or pass `confirmRepair: true` to replace the original.",
            file_stem(path)
        )));
    }
    Ok(())
}

/// Saving over the tab's own file would lose what another app wrote to it since (#1330).
fn refuse_overwriting_changes(on_disk: Option<&crate::library::Stamp>, path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    match (on_disk, crate::file_access::stamp(path)) {
        (Some(was), Ok(now)) if now != *was => Err(EngineError::SaveConflict(format!(
            "{} wasn't saved: the file changed on disk since it was opened or saved here. Save as to keep your changes in another file.",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// The branch tabs of the file in tab `uid` were saved with it, as they are now (a save finishing
/// later is [`FileSnapshot::saved_as_of`]).
fn branch_tabs_saved(s: &mut Session, uid: u64) {
    for tab in s.docs.iter_mut().filter(|d| d.branch_of.as_ref().is_some_and(|(m, _)| *m == uid)) {
        tab.mark_saved();
    }
}

pub(super) fn color_profile(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "file.colorProfile";
    let Some(name) = string(p, "profile") else {
        s.request_ui("dialog.colorProfile", json!({}));
        return Ok(json!({"profile": s.doc()?.color_profile.id(), "changed": false}));
    };
    let profile = lantern_fig_color::ColorProfile::parse(&name).ok_or_else(|| bad(cmd, "profile: srgb or displayP3"))?;
    let convert = boolean(p, "convert").unwrap_or(true);
    let changed = s.doc()?.color_profile != profile && s.doc_mut()?.set_color_profile(profile, convert);
    Ok(json!({"profile": profile.id(), "changed": changed}))
}

/// Native saves act on the current document. Invalid destinations and pending choices leave the preview open.
pub(crate) fn save_ends_preview(s: &Session, cmd: &str, p: &Value) -> bool {
    let ds = s.docs.get(crate::branches::file_tab(s));
    let path = string(p, "path").or_else(|| if cmd == "file.save" { ds.and_then(|d| d.path.clone()) } else { None });
    path.map_or_else(
        || cmd == "file.saveAs" && wants_data(p),
        |path| native_target(&path).is_ok_and(|path| repair_confirmed(p) || !ds.is_some_and(|d| d.replaces_repaired_file(&path))),
    )
}

fn repair_confirmed(p: &Value) -> bool {
    p.get("confirmRepair").and_then(Value::as_bool) == Some(true)
}

/// `file.saveAs` asked for the file's bytes instead of a path to write (the browser's download).
fn wants_data(p: &Value) -> bool {
    p.get("data").and_then(Value::as_bool) == Some(true)
}

/// Save the file of the active tab (the main file for a branch tab, with its branches).
/// Without a path the file comes back as base64 `data` for the caller to deliver (#969). Saved
/// to another file, the document takes that file's name, as its tab does.
fn save_to(s: &mut Session, path: Option<String>, p: &Value) -> Result<Value> {
    let i = crate::branches::file_tab(s);
    let Some(path) = path else {
        // A download writes over no file.
        let ds = s.docs.get(i).ok_or(EngineError::NoDocument)?;
        let bytes = FileSnapshot::of(ds).encode()?;
        // The download can still be refused: the caller marks the file saved once it was delivered.
        let name = ds.picked_native_name.clone().filter(|_| !boolean(p, "newName").unwrap_or(false))
            .unwrap_or_else(|| format!("{}.{}", ds.doc.name, lantern_fig_format::EXTENSION));
        let out = json!({"name": name, "bytes": bytes.len(), "data": base64::engine::general_purpose::STANDARD.encode(&bytes)});
        return Ok(with_font_warning(&ds.doc, out));
    };
    let path = native_target(&path)?;
    let overwrite = p.get("overwrite").and_then(Value::as_bool) == Some(true);
    check_destination(s, i, &path, overwrite, repair_confirmed(p))?;
    let create_only = must_create(s, i, &path, overwrite)?;
    if let Some(uid) = s.docs.get(i).map(|ds| ds.uid) {
        cancel_saves(s, uid);
    }
    save_native(s, i, path, overwrite, create_only)
}

/// Write tab `i`'s file to `path` (its checks passed) and mark it saved.
#[cfg(not(target_arch = "wasm32"))]
fn save_native(s: &mut Session, i: usize, path: String, overwrite: bool, create_only: bool) -> Result<Value> {
    let ds = s.docs.get_mut(i).ok_or(EngineError::NoDocument)?;
    Ok(PreparedNativeSave::of(ds, path, overwrite, create_only)?.write()?.commit(s))
}

/// Write tab `i`'s file to `path` (its checks passed) and mark it saved.
#[cfg(target_arch = "wasm32")]
fn save_native(s: &mut Session, i: usize, path: String, _overwrite: bool, _create_only: bool) -> Result<Value> {
    let ds = s.docs.get_mut(i).ok_or(EngineError::NoDocument)?;
    let snapshot = named_snapshot(ds, &path);
    let bytes = snapshot.encode_at(Some(&path))?;
    write(&path, &bytes)?;
    let snapshot_doc = snapshot.doc.clone();
    ds.doc = snapshot.doc;
    ds.path = Some(path.clone());
    ds.note_disk_save(crate::library::stat(&path).ok());
    mark_saved(s, &json!({}))?;
    remember(s, &path);
    Ok(with_font_warning(&snapshot_doc, json!({"path": path, "bytes": bytes.len()})))
}

/// `out`, a save's result, with a warning when the file couldn't record every font `doc` uses
/// ([`crate::fonts::records_every_font`]).
fn with_font_warning(doc: &Document, mut out: Value) -> Value {
    if !crate::fonts::records_every_font(doc) {
        out["warnings"] =
            json!(["the file's font record may be incomplete: text is bound to font variables in more mode combinations than are checked"]);
    }
    out
}

/// The file of the active tab (with its branch tabs) now matches what was written or delivered.
pub(super) fn mark_saved(s: &mut Session, _: &Value) -> Result<Value> {
    let i = crate::branches::file_tab(s);
    let ds = s.docs.get_mut(i).ok_or(EngineError::NoDocument)?;
    ds.mark_saved();
    ds.revision += 1;
    let uid = ds.uid;
    branch_tabs_saved(s, uid);
    Ok(json!({"saved": true}))
}

/// A native save's checks and snapshot, taken on the session's thread so the slow part (the
/// thumbnail, the encoding and the write) can run on another: [`write`](Self::write) there, then
/// [`commit`](CompletedNativeSave::commit) back here. `file.save` runs the three in a row.
#[cfg(not(target_arch = "wasm32"))]
pub struct PreparedNativeSave {
    snapshot: FileSnapshot,
    path: String,
    /// The tab's document when the snapshot was taken, before it took the new file's name.
    before: Arc<Document>,
    extra_stores: Vec<Arc<dyn lantern_fig_doc::ImageLoader>>,
    /// The tab's own file as it was on disk, rechecked right before it is replaced: another app
    /// can change it while the file is written. `None` with `overwrite` or for another file.
    on_disk: Option<crate::library::Stamp>,
    create_only: bool,
    /// Open until the tab is reverted or closed ([`cancel_saves`]); held while the file is replaced.
    gate: Arc<std::sync::Mutex<bool>>,
}

/// A native save written to disk, to [`commit`](Self::commit) on the session's thread.
#[cfg(not(target_arch = "wasm32"))]
pub struct CompletedNativeSave {
    prepared: PreparedNativeSave,
    result: Value,
    destination: std::path::PathBuf,
    on_disk: Option<crate::library::Stamp>,
}

#[cfg(not(target_arch = "wasm32"))]
impl PreparedNativeSave {
    /// `file.save` with `p`, prepared as [`Session::execute`] would start it, for writing on
    /// another thread. `None` when the command must run itself: a file with no path
    /// yet, or a version shown in place of the document.
    pub fn prepare(s: &mut Session, p: &Value) -> Result<Option<Self>> {
        crate::cmd::refuse_unknown_params("file.save", p)?;
        crate::branches::sync(s);
        let i = crate::branches::file_tab(s);
        let ds = s.docs.get(i).ok_or(EngineError::NoDocument)?;
        let Some(path) = string(p, "path").or_else(|| ds.path.clone()).filter(|_| ds.preview.is_none()) else {
            return Ok(None);
        };
        // The tab's own file in another format (a Lantern Fig `.json`): `file.save` itself asks for Save as.
        if string(p, "path").is_none() && !ext(&path).is_empty() && !lantern_fig_format::is_native_extension(&ext(&path)) {
            return Ok(None);
        }
        let overwrite = p.get("overwrite").and_then(Value::as_bool) == Some(true);
        let path = native_target(&path)?;
        check_destination(s, i, &path, overwrite, repair_confirmed(p))?;
        let create_only = must_create(s, i, &path, overwrite)?;
        Self::prepare_tab(s, i, path, overwrite, create_only).map(Some)
    }

    /// Prepare the current tab's native Save As after the picker chose a destination.
    pub fn prepare_as(s: &mut Session, path: &str, confirm_repair: bool) -> Result<Option<Self>> {
        crate::branches::sync(s);
        let i = crate::branches::file_tab(s);
        if ext(path) == "fig" || s.docs.get(i).is_some_and(|d| d.preview.is_some() || d.text_preview.is_some()) {
            return Ok(None);
        }
        // The picker already confirmed replacing an existing file.
        let path = native_target(path)?;
        check_destination(s, i, &path, false, confirm_repair)?;
        Self::prepare_tab(s, i, path, false, false).map(Some)
    }

    /// Use the same streamed atomic save and cancellation gate for automatic and explicit writes.
    pub fn prepare_auto(s: &mut Session, uid: u64) -> Result<Option<Self>> {
        let Some(i) = s.docs.iter().position(|d| d.uid == uid && d.path.is_some() && !d.has_repaired_file()) else { return Ok(None) };
        let ds = &s.docs[i];
        let path = ds.path.clone().ok_or(EngineError::NoDocument)?;
        // The same guard as an explicit save: an imported `.fig` and a preview are never written back.
        if ext(&path) == "fig" || ds.preview.is_some() || ds.text_preview.is_some() || !lantern_fig_format::is_native_extension(&ext(&path)) {
            return Ok(None);
        }
        refuse_dropping_images(ds, &path)?;
        refuse_overwriting_changes(ds.on_disk.as_ref(), &path)?;
        Self::prepare_tab(s, i, path, false, false).map(Some)
    }

    fn prepare_tab(s: &mut Session, i: usize, path: String, overwrite: bool, create_only: bool) -> Result<Self> {
        let prepared = Self::of(s.docs.get_mut(i).ok_or(EngineError::NoDocument)?, path, overwrite, create_only)?;
        s.save_gates.retain(|(_, gate)| gate.strong_count() > 0);
        s.save_gates.push((prepared.snapshot.uid, Arc::downgrade(&prepared.gate)));
        Ok(prepared)
    }

    /// The snapshot of `ds` saved to `path` (whose checks passed), with the images it needs from
    /// the file it replaces pinned.
    fn of(ds: &mut DocState, path: String, overwrite: bool, create_only: bool) -> Result<Self> {
        let before = ds.doc.clone();
        let snapshot = named_snapshot(ds, &path);
        let live = lantern_fig_format::collect_live_images_carrying(&snapshot.doc, &snapshot.versions, &snapshot.branches, &snapshot.carried);
        let extra_stores = ds.pin_lazy_images_before_replace(&path, &live)?;
        let own_file = ds.path.as_deref().is_some_and(|p| crate::file_access::same_file(p, &path));
        let on_disk = ds.on_disk.clone().filter(|_| !overwrite && own_file);
        Ok(Self { snapshot, path, before, extra_stores, on_disk, create_only, gate: Arc::new(std::sync::Mutex::new(true)) })
    }

    /// Render the thumbnail and write the file atomically (any thread).
    pub fn write(self) -> Result<CompletedNativeSave> {
        let (doc_to_save, thumb) = self.snapshot.prepared(Some(&self.path));
        let (written, on_disk, destination) = crate::file_access::save_native_file_carrying_stamped(
            &self.path,
            &doc_to_save,
            thumb.as_deref(),
            (self.snapshot.versions.as_slice(), self.snapshot.branches.as_slice(), &self.snapshot.carried),
            &self.extra_stores,
            self.create_only,
            |target| {
                // Held through the rename: a revert or close waits for it, or shuts the gate first.
                let open = self.gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if !*open {
                    return Err(EngineError::Other(format!(
                        "{} wasn't saved: it was reverted or closed while it was being written",
                        file_stem(&self.path)
                    )));
                }
                refuse_overwriting_changes(self.on_disk.as_ref(), target)?;
                Ok(open)
            },
        )?;
        let bytes = usize::try_from(written).unwrap_or(usize::MAX);
        let result = with_font_warning(&self.snapshot.doc, json!({"path": self.path, "bytes": bytes}));
        Ok(CompletedNativeSave { prepared: self, result, destination, on_disk })
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl CompletedNativeSave {
    /// The tab is saved as of the snapshot; edits made while the file was written stay unsaved.
    /// Nothing changes when the tab was closed, saved, reverted or given another path since.
    pub fn commit(self, s: &mut Session) -> Value {
        self.commit_with(s, true)
    }

    /// Automatic saves leave the recent-file order and the tab name alone.
    pub fn commit_auto(self, s: &mut Session) -> Value {
        self.commit_with(s, false)
    }

    fn commit_with(self, s: &mut Session, remember_path: bool) -> Value {
        let Self { prepared: PreparedNativeSave { mut snapshot, path, before, .. }, result, destination, on_disk } = self;
        if let Some(ds) = snapshot.tab(s) {
            if snapshot.path.as_deref() != Some(path.as_str()) {
                if Arc::ptr_eq(&ds.doc, &before) {
                    // No edit since: the tab shows the saved document itself, so it reads as saved.
                    ds.doc = snapshot.doc.clone();
                } else {
                    Arc::make_mut(&mut ds.doc).name = file_stem(&path);
                }
                ds.path = Some(path.clone());
                snapshot.path = Some(path.clone());
            }
            ds.carried.saved_to(destination, &snapshot.branches, snapshot.doc.published.is_some());
            ds.note_disk_save(on_disk);
        }
        snapshot.saved_as_of(s);
        if remember_path {
            remember(s, &path);
        }
        result
    }
}

/// Tab `uid` was reverted or closed: its background saves still to replace the file don't, so the
/// file keeps what the tab went back to. One replacing it right now finishes first.
pub(crate) fn cancel_saves(s: &mut Session, uid: u64) {
    s.save_gates.retain(|(u, gate)| match gate.upgrade() {
        Some(gate) if *u == uid => {
            *gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = false;
            false
        }
        Some(_) => true,
        None => false,
    });
}

/// The snapshot of `ds` written to `path`: saved to another file, the document takes its name.
fn named_snapshot(ds: &DocState, path: &str) -> FileSnapshot {
    let mut snapshot = FileSnapshot::of(ds);
    if ds.path.as_deref() != Some(path) {
        Arc::make_mut(&mut snapshot.doc).name = file_stem(path);
    }
    snapshot
}

/// Refuse writing tab `i`'s file to `path` when another tab has that file open, when it would drop
/// images that weren't loaded, when repairs weren't confirmed, or (without `overwrite`) when
/// its own file changed on disk.
fn check_destination(s: &Session, i: usize, path: &str, overwrite: bool, confirm_repair: bool) -> Result<()> {
    if s.docs.iter().enumerate().any(|(j, d)| j != i && d.path.as_deref().is_some_and(|p| crate::file_access::same_file(p, path))) {
        return Err(EngineError::Other(format!("{} is already open in another tab: switch to it, or save under another name", file_stem(path))));
    }
    let ds = s.docs.get(i).ok_or(EngineError::NoDocument)?;
    refuse_dropping_images(ds, path)?;
    refuse_unconfirmed_repair(ds, path, confirm_repair)?;
    if !overwrite && ds.path.as_deref().is_some_and(|p| crate::file_access::same_file(p, path)) {
        refuse_overwriting_changes(ds.on_disk.as_ref(), path)?;
    }
    Ok(())
}

/// The file a native save writes for `path`: a bare name gets `.lfig`, a native extension is kept,
/// and any other extension is refused (a save never writes native data over a PNG, a text file, ...).
fn native_target(path: &str) -> Result<String> {
    let target = Path::new(path);
    if target.file_name().is_none() {
        return Err(EngineError::Other("a native save needs a file name".into()));
    }
    let e = ext(path);
    if e.is_empty() {
        return Ok(target.with_extension(lantern_fig_format::EXTENSION).to_string_lossy().into_owned());
    }
    if lantern_fig_format::is_native_extension(&e) {
        return Ok(path.to_owned());
    }
    Err(EngineError::Other(format!(
        "{}: save requires .{} or .{} (use file.export for other formats)",
        file_stem(path),
        lantern_fig_format::EXTENSION,
        lantern_fig_format::LEGACY_EXTENSION,
    )))
}

/// Refuse (without `overwrite`) replacing a file that exists and isn't tab `i`'s own file.
#[cfg(not(target_arch = "wasm32"))]
fn must_create(s: &Session, i: usize, path: &str, overwrite: bool) -> Result<bool> {
    // Outside the automation roots the answer is the roots' refusal, never whether a file is there.
    let target = crate::file_access::allow(path, crate::file_access::Access::Write)?;
    let own = s.docs.get(i).and_then(|ds| ds.path.as_deref()).is_some_and(|p| crate::file_access::same_file(p, path));
    let create_only = !own && !overwrite;
    if create_only && std::fs::symlink_metadata(target).is_ok() {
        return Err(EngineError::Other(format!("{} already exists and is not this document's file: pass `overwrite: true` to replace it", file_stem(path))));
    }
    Ok(create_only)
}

#[cfg(target_arch = "wasm32")]
fn must_create(_s: &Session, _i: usize, _path: &str, _overwrite: bool) -> Result<bool> {
    Ok(false)
}

/// Save to an explicit or current native path, retaining the explicit overwrite opt-in and
/// requesting Save as when no usable native path exists.
pub(super) fn save(s: &mut Session, p: &Value) -> Result<Value> {
    if let Some(path) = string(p, "path") {
        return save_to(s, Some(path), p);
    }
    let ds = s.docs.get(crate::branches::file_tab(s)).ok_or(EngineError::NoDocument)?;
    match ds.path.clone() {
        // Earlier builds wrote native data under a .fig name: never overwrite that file with an export.
        Some(path) if ext(&path) == "fig" => {
            s.request_ui("dialog.saveAs", json!({}));
            Err(EngineError::Disabled("file.save".into(), "the saved path ends in .fig: choose Save as or pass `path`".into()))
        }
        // A document opened from another format (a Lantern Fig `.json`) is saved as a native file of its own.
        Some(path) if !ext(&path).is_empty() && !lantern_fig_format::is_native_extension(&ext(&path)) => {
            s.request_ui("dialog.saveAs", json!({}));
            Err(EngineError::Disabled("file.save".into(), format!("the file's path ends in .{}: choose Save as or pass `path`", ext(&path))))
        }
        Some(path) => save_to(s, Some(path), p),
        None => {
            s.request_ui("dialog.saveAs", json!({}));
            Err(EngineError::Disabled("file.save".into(), "the file has no path yet: pass `path`".into()))
        }
    }
}

pub(super) fn save_as(s: &mut Session, p: &Value) -> Result<Value> {
    match string(p, "path") {
        Some(path) => save_to(s, Some(path), p),
        None if wants_data(p) => save_to(s, None, p),
        None => {
            s.request_ui("dialog.saveAs", json!({}));
            Err(EngineError::Disabled("file.saveAs".into(), "pass `path`".into()))
        }
    }
}
