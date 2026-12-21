// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use super::view_state::ViewState;
use super::{
    Arc, BTreeMap, BTreeSet, Deserialize, Document, NodeId, Serialize, cmd, components, file_access, guides, library, rotation_origin, vectoredit,
};

/// One undo step.
#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub label: String,
    pub doc: Arc<Document>,
    pub selection: Vec<NodeId>,
    pub page: NodeId,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    pub undo: Vec<HistoryEntry>,
    pub redo: Vec<HistoryEntry>,
    pub limit: usize,
    /// Inside a group, the undo depth just after the step the group pushed: the group's later
    /// edits add to that step instead of keeping a snapshot each (#1099).
    pub(crate) group_step: Option<usize>,
    /// How many layers each undo step touched, by the address of the snapshot it holds (see
    /// [`UNDO_TOUCHED_BUDGET`]).
    touched: std::collections::HashMap<usize, usize>,
}

/// The most layers all the undo steps together may have touched: a bulk edit of a huge file
/// keeps a copy of every layer it changed in its step, so a count of steps alone doesn't bound
/// the memory. Past it the oldest steps go first (the newest step always stays).
pub const UNDO_TOUCHED_BUDGET: usize = 2_000_000;

impl History {
    /// Drop the oldest undo steps while the layers they touched add up to more than `budget`; the
    /// newest step stays. `touched` of the step just pushed is `now`.
    fn trim_to(&mut self, budget: usize) {
        let key = |e: &HistoryEntry| Arc::as_ptr(&e.doc) as usize;
        let mut total: usize = self.undo.iter().map(|e| self.touched.get(&key(e)).copied().unwrap_or(1)).sum();
        let mut drop = 0;
        while total > budget && drop + 1 < self.undo.len() {
            total -= self.touched.get(&key(&self.undo[drop])).copied().unwrap_or(1);
            drop += 1;
        }
        self.undo.drain(..drop);
        // Remember only the steps still held (a step taken back moves to the redo list).
        let held: std::collections::HashSet<usize> = self.undo.iter().chain(&self.redo).map(key).collect();
        self.touched.retain(|k, _| held.contains(k));
    }
}

/// An in-progress gesture: the document before it started, so previews re-apply from scratch.
#[derive(Clone, Debug)]
pub struct Interaction {
    pub label: String,
    pub doc: Arc<Document>,
    pub selection: Vec<NodeId>,
    /// The gesture so far only moved the selected layers by this much (page units) from `doc`:
    /// their outlines, box and everything else that doesn't depend on where they are can follow
    /// by shifting what was worked out from `doc` (#1571). `None` for any other change.
    pub moved_by: Option<(f64, f64)>,
}

/// The text being edited on the canvas.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextEdit {
    pub id: NodeId,
    /// Caret position and selection anchor (char indices).
    pub caret: usize,
    pub anchor: usize,
    /// The node was created by this edit (deleted if left empty).
    pub created: bool,
    /// Identity of this editing session (`textedit::begin` assigns a fresh one).
    ///
    /// The IME owner is `(document uid, node)`, which stays the same through ordinary edits
    /// and caret moves; this token changes only when editing is started again, so an IME
    /// context is never silently inherited by a replaced target that reuses the same node.
    ///
    /// It is deliberately not serialized: current consumers only inspect a live session. A
    /// serialized `TextEdit` restored from data would get zero here, so it must not be restored
    /// into a live editor without minting (or otherwise invalidating) a new session.
    #[serde(default, skip_serializing)]
    pub editing_session: u64,
    /// An IME composition in progress, shown inline at the caret; the document gets it on commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preedit: Option<Preedit>,
}

/// IME composition text (not yet in the document) and the IME's cursor inside it (chars).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preedit {
    pub text: String,
    pub cursor: usize,
}

/// Per-document editing state.
#[derive(Clone, Debug)]
pub struct DocState {
    pub doc: Arc<Document>,
    pub selection: Vec<NodeId>,
    pub page: NodeId,
    pub history: History,
    pub(crate) saved_doc: Arc<Document>,
    pub path: Option<String>,
    /// A Save As suggestion and overwrite guard for a recovered local file.
    pub recovery_origin: Option<lantern_fig_format::RecoveryOrigin>,
    /// The native filename supplied when opening from bytes, for browser Save.
    pub(crate) picked_native_name: Option<String>,
    pub revision: u64,
    pub view: ViewState,
    pub interaction: Option<Interaction>,
    pub text_edit: Option<TextEdit>,
    /// Hovered node (canvas hover outline).
    pub hover: Option<NodeId>,
    /// Vector edit mode: the vector being edited, its selected points and the edit tool.
    pub vector_edit: Option<vectoredit::VectorEdit>,
    pub uid: u64,
    /// The file's version history, oldest first (saved in the `.figcraft` file; not undoable).
    pub versions: Vec<lantern_fig_format::Version>,
    /// The file's branches (saved in the `.figcraft` file; not undoable).
    pub branches: Vec<lantern_fig_format::Branch>,
    /// Versions, branches and a published library the file holds that weren't loaded (past a
    /// budget, or unreadable): every save of the file writes them back unchanged.
    pub(crate) carried: lantern_fig_format::Carried,
    /// This tab shows a branch: the `uid` of its main file's tab and the branch id. Its edits go
    /// into the main file's branch (and are saved with the main file).
    pub branch_of: Option<(u64, String)>,
    /// The version history or the branches changed since the last save.
    pub(crate) versions_changed: bool,
    /// A version shown in place of the document (read-only).
    pub preview: Option<VersionPreview>,
    /// The document under a live text preview (a hovered font family or style, text style or
    /// font instance, a dragged axis slider): `doc` shows the preview until [`textpreview::end`] puts this back.
    pub text_preview: Option<Arc<Document>>,
    /// The document as of the last version saved or restored (none yet): autosaves, restores and
    /// merges only add a checkpoint for changes since.
    checkpoint: Option<Arc<Document>>,
    /// Dev Mode focus view: the frame or section shown alone on the canvas (see [`Self::focused`]).
    pub focus: Option<NodeId>,
    /// The ruler guide clicked last: its page or frame and index (see [`Self::selected_guide`]).
    pub guide: Option<(NodeId, usize)>,
    /// The selection's rotation origin, when moved or shown (see [`rotation_origin`]; not saved).
    pub(crate) rotation_origin: Option<rotation_origin::RotationOrigin>,
    /// The View toggles the preferences keep were applied ([`Session::apply_view_prefs`]).
    pub(crate) view_from_prefs: bool,
    /// The last duplicate while its copies are the selection: Duplicate repeats its offset (see
    /// [`cmd::edit::Duplicated`]; not saved).
    pub(crate) last_duplicate: Option<cmd::edit::Duplicated>,
    images_left_in_file: Option<(String, usize)>,
    /// The current file was opened with repairs and needs confirmation before replacing it.
    pub(crate) repaired_file: bool,
    /// The file on disk as this tab last read or wrote it: a save refuses to replace what another
    /// app (lantern-fig-cli, say) wrote to it since (#1330).
    pub(crate) on_disk: Option<library::Stamp>,
    /// Successful disk saves of this tab, including saves that leave newer edits unsaved.
    pub(crate) disk_saves: u64,
    /// A failed external refresh and its next automatic retry (transient, never saved).
    pub refresh_failure: Option<cmd::file::RefreshFailure>,
    /// Image fills being edited in another app (`image.editInLanternPhoto`; not saved).
    pub(crate) image_edits: Vec<cmd::image::ImageEdit>,
    /// The stamp each edited image file had when Lantern Fig last wrote it (not saved).
    pub(crate) image_writes: BTreeMap<String, file_access::Stamp>,
    /// Where each page's view was left in this session (its centre and zoom; see
    /// [`Self::open_page`]; not saved).
    pub(crate) page_views: BTreeMap<NodeId, (f64, f64, f64)>,
    /// The canvas fits the page's content when it first gets its size. Off when the view was
    /// restored from where the file was left ([`Session::restore_view`]).
    pub fit_when_sized: bool,
}

/// A version shown on the canvas in place of the document: read-only until it's restored or the
/// preview ends, which puts the document back as it was.
#[derive(Clone, Debug)]
pub struct VersionPreview {
    pub id: String,
    pub name: String,
    /// When the version was saved (Unix seconds).
    pub time: u64,
    pub(crate) doc: Arc<Document>,
    pub(crate) selection: Vec<NodeId>,
    pub(crate) page: NodeId,
}

/// Why edits are refused while a version is shown.
pub const PREVIEW_READ_ONLY: &str = "you're viewing an earlier version: restore it or go back to the current version to edit";

/// Commands that first end a version preview: they act on the document itself. Saving does so
/// only with a native destination; export copies and pending format choices keep the preview.
pub(crate) const ENDS_PREVIEW: &[&str] =
    &["file.save", "file.saveAs", "file.markSaved", "file.close", "file.revert", "file.saveVersion", "file.duplicate", "version.restore"];

static NEXT_UID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl DocState {
    pub fn new(mut doc: Document, path: Option<String>) -> Self {
        if doc.pages.is_empty() {
            doc.repair();
        }
        doc.link_layer_text_styles();
        cmd::styles::apply_paint_bindings_on_load(&mut doc);
        components::mark_layer_modes(&mut doc);
        // Initial import settlement belongs to the saved baseline, not the user's first edit.
        let page = doc.current_page.filter(|p| doc.pages.contains(p)).or_else(|| doc.first_page()).unwrap_or(NodeId(0));
        let doc = Arc::new(doc);
        let mut st = Self {
            checkpoint: None,
            saved_doc: doc.clone(),
            doc,
            selection: Vec::new(),
            page,
            history: History { limit: 1000, ..Default::default() },
            path,
            recovery_origin: None,
            picked_native_name: None,
            revision: 1,
            view: ViewState::default(),
            interaction: None,
            text_edit: None,
            hover: None,
            vector_edit: None,
            uid: NEXT_UID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            versions: Vec::new(),
            branches: Vec::new(),
            carried: lantern_fig_format::Carried::default(),
            branch_of: None,
            versions_changed: false,
            preview: None,
            text_preview: None,
            focus: None,
            guide: None,
            rotation_origin: None,
            view_from_prefs: false,
            last_duplicate: None,
            images_left_in_file: None,
            repaired_file: false,
            on_disk: None,
            disk_saves: 0,
            refresh_failure: None,
            image_edits: Vec::new(),
            image_writes: BTreeMap::new(),
            page_views: BTreeMap::new(),
            fit_when_sized: true,
        };
        st.zoom_to_fit();
        st
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn assign_new_uid(&mut self) {
        self.uid = NEXT_UID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn with_images_left_in_file(mut self, path: &str, count: usize) -> Self {
        self.images_left_in_file = (count > 0).then(|| (path.to_string(), count));
        self
    }

    /// The tab's file was saved; any failed refresh is obsolete.
    pub(crate) fn note_disk_save(&mut self, stamp: Option<library::Stamp>) {
        self.repaired_file = false;
        self.recovery_origin = None;
        self.on_disk = stamp;
        self.refresh_failure = None;
        self.disk_saves += 1;
    }

    /// Number of completed disk saves since this tab opened.
    pub fn disk_saves(&self) -> u64 {
        self.disk_saves
    }

    pub fn images_lost_saving_to(&self, path: &str) -> Option<usize> {
        self.images_left_in_file.as_ref().filter(|(file, _)| file_access::same_file(file, path)).map(|(_, count)| *count)
            .or_else(|| {
                self.recovery_origin.as_ref()
                    .filter(|origin| origin.images_missing > 0 && file_access::same_file(&origin.path, path))
                    .map(|origin| origin.images_missing)
            })
    }

    /// Whether auto-save is paused until an explicit disk save succeeds.
    pub fn has_repaired_file(&self) -> bool {
        self.repaired_file
    }

    pub(crate) fn replaces_repaired_file(&self, path: &str) -> bool {
        self.repaired_file && self.path.as_deref().is_some_and(|p| file_access::same_file(p, path))
    }

    /// Before replacing `path` on disk with a newly streamed archive holding `live`, pin
    /// (materialize into memory) any lazy image held in undo/redo/saved/preview snapshots whose
    /// backing store points to `path` and that the new file won't hold the same bytes for under
    /// its key (absent from `live`, or replaced there), and return all matching
    /// backing stores so their open file handles can be released across the atomic rename (#1313).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn pin_lazy_images_before_replace(
        &mut self,
        path: &str,
        live: &BTreeMap<String, lantern_fig_doc::ImageData>,
    ) -> crate::Result<Vec<Arc<dyn lantern_fig_doc::ImageLoader>>> {
        let mut seen = BTreeSet::new();
        let mut stores = Vec::new();
        let mut pinned_cache: BTreeMap<(u64, String), lantern_fig_doc::ImageData> = BTreeMap::new();
        let mut pin_doc = |doc_arc: &mut Arc<Document>| -> crate::Result<()> {
            let mut to_pin: Vec<(String, lantern_fig_doc::ImageData)> = Vec::new();
            for (k, img) in &doc_arc.images {
                if let Some(loader) = img.loader()
                    && let Some(src) = loader.source_path()
                    && file_access::same_file(src, path)
                {
                    if seen.insert(loader.store_id()) {
                        stores.push(Arc::clone(loader));
                    }
                    if live.get(k) != Some(img) {
                        let pinned = if let Some(cached) = pinned_cache.get(&(loader.store_id(), k.clone())) {
                            cached.clone()
                        } else {
                            let materialized = img.materialize().ok_or_else(|| {
                                crate::EngineError::Other(format!("failed to read image '{k}' from '{path}' to preserve undo history before saving"))
                            })?;
                            pinned_cache.insert((loader.store_id(), k.clone()), materialized.clone());
                            materialized
                        };
                        to_pin.push((k.clone(), pinned));
                    }
                }
            }
            if !to_pin.is_empty() {
                let doc_mut = Arc::make_mut(doc_arc);
                for (k, pinned) in to_pin {
                    doc_mut.images.insert(k, pinned);
                }
            }
            Ok(())
        };
        pin_doc(&mut self.saved_doc)?;
        if let Some(c) = self.checkpoint.as_mut() {
            pin_doc(c)?;
        }
        for e in &mut self.history.undo {
            pin_doc(&mut e.doc)?;
        }
        for e in &mut self.history.redo {
            pin_doc(&mut e.doc)?;
        }
        if let Some(i) = self.interaction.as_mut() {
            pin_doc(&mut i.doc)?;
        }
        if let Some(p) = self.preview.as_mut() {
            pin_doc(&mut p.doc)?;
        }
        if let Some(t) = self.text_preview.as_mut() {
            pin_doc(t)?;
        }
        Ok(stores)
    }

    /// The selected ruler guide (its owner and index): it counts while no layer is selected and it
    /// is still there on this page.
    pub fn selected_guide(&self) -> Option<(NodeId, usize)> {
        let (owner, i) = self.guide.filter(|_| self.selection.is_empty())?;
        let on_page = owner == self.page || self.doc.top_level_frame(owner).is_some_and(|f| self.doc.ancestors(f).contains(&self.page));
        (on_page && guides::keeps_guides(&self.doc, owner) && self.doc.node(owner).is_some_and(|n| i < n.guides().len())).then_some((owner, i))
    }

    /// With the version history read from its file.
    pub fn with_versions(mut self, versions: Vec<lantern_fig_format::Version>) -> Self {
        self.versions = versions;
        self
    }

    /// With the branches read from its file.
    pub fn with_branches(mut self, branches: Vec<lantern_fig_format::Branch>) -> Self {
        self.branches = branches;
        self
    }

    /// With what its file holds that wasn't loaded ([`lantern_fig_format::Loaded::carried`]), so
    /// saving the file keeps it.
    pub fn with_carried(mut self, carried: lantern_fig_format::Carried) -> Self {
        self.carried = carried;
        self
    }

    /// Unloaded archive entries this document carries through saves and recovery snapshots.
    pub fn carried(&self) -> &lantern_fig_format::Carried {
        &self.carried
    }

    /// The branches, for editing (the file then has unsaved changes).
    pub fn branches_mut(&mut self) -> &mut Vec<lantern_fig_format::Branch> {
        self.versions_changed = true;
        &mut self.branches
    }

    /// The document itself, not a version or live text preview shown in its place.
    pub fn document_itself(&self) -> &Arc<Document> {
        self.preview.as_ref().map(|p| &p.doc).or(self.text_preview.as_ref()).unwrap_or(&self.doc)
    }

    /// The version history, for editing (the file then has unsaved changes).
    pub fn versions_mut(&mut self) -> &mut Vec<lantern_fig_format::Version> {
        self.versions_changed = true;
        &mut self.versions
    }

    /// The document changed since the last version was saved or restored (always, before one).
    pub fn changed_since_checkpoint(&self) -> bool {
        let doc = self.preview.as_ref().map_or(&self.doc, |p| &p.doc);
        // Normalising after a command can copy a document without changing it: compare contents then.
        self.checkpoint.as_ref().is_none_or(|c| !Arc::ptr_eq(doc, c) && **doc != **c)
    }

    /// Note that a version of the current document was just saved (or restored).
    pub(crate) fn mark_checkpoint(&mut self) {
        self.checkpoint = Some(self.doc.clone());
    }

    /// Push a snapshot undo step: the document was `before` (shown with `selection` on `page`).
    pub(crate) fn push_undo(&mut self, label: &str, before: Arc<Document>, selection: Vec<NodeId>, page: NodeId) {
        let touched = self.doc.changed_ids(&before, UNDO_TOUCHED_BUDGET + 1).map_or(UNDO_TOUCHED_BUDGET + 1, |ids| ids.len()).max(1);
        self.history.touched.insert(Arc::as_ptr(&before) as usize, touched);
        self.history.undo.push(HistoryEntry { label: label.to_string(), doc: before, selection, page });
        if self.history.undo.len() > self.history.limit.max(1) {
            self.history.undo.remove(0);
        }
        self.history.redo.clear();
        self.history.trim_to(UNDO_TOUCHED_BUDGET);
    }

    pub fn is_dirty(&self) -> bool {
        !Arc::ptr_eq(self.document_itself(), &self.saved_doc) || self.versions_changed
    }

    /// Show `version` in place of the document (or switch to it from another preview).
    pub fn start_preview(&mut self, id: &str, name: &str, time: u64, doc: Arc<Document>) {
        self.end_preview();
        self.preview = Some(VersionPreview {
            id: id.to_string(),
            name: name.to_string(),
            time,
            doc: std::mem::replace(&mut self.doc, doc),
            selection: std::mem::take(&mut self.selection),
            page: self.page,
        });
        self.page = Some(self.page)
            .filter(|pg| self.doc.pages.contains(pg))
            .or_else(|| self.doc.current_page.filter(|pg| self.doc.pages.contains(pg)))
            .or_else(|| self.doc.first_page())
            .unwrap_or(self.page);
        self.text_edit = None;
        self.vector_edit = None;
        self.interaction = None;
        self.revision += 1;
    }

    /// End a version preview, putting the document, selection and page back. False when none.
    pub fn end_preview(&mut self) -> bool {
        let Some(p) = self.preview.take() else { return false };
        self.doc = p.doc;
        self.selection = p.selection;
        self.page = p.page;
        self.text_edit = None;
        self.vector_edit = None;
        self.interaction = None;
        self.clean_selection();
        self.revision += 1;
        true
    }

    /// Shown as having unsaved changes until it is saved (a document recovered after a crash).
    pub fn unsaved(mut self) -> Self {
        self.saved_doc = Arc::new(Document::new(self.doc.name.clone()));
        self
    }

    pub fn mark_saved(&mut self) {
        self.saved_doc = self.doc.clone();
        self.versions_changed = false;
    }

    pub fn doc_mut(&mut self) -> &mut Document {
        Arc::make_mut(&mut self.doc)
    }

    /// Fit the current page's content (or centre on the origin when empty).
    /// Show `page` at the view it was left at in this session, or one that fits its content the
    /// first time; the page shown till now keeps its view for when it comes back. The page shown
    /// already keeps its view.
    pub fn open_page(&mut self, page: NodeId) {
        if page == self.page {
            return;
        }
        self.page_views.insert(self.page, (self.view.cx, self.view.cy, self.view.zoom));
        self.page = page;
        match self.page_views.get(&page) {
            Some(&(cx, cy, zoom)) => (self.view.cx, self.view.cy, self.view.zoom) = (cx, cy, zoom),
            None => self.zoom_to_fit(),
        }
    }

    /// Each page's view as left: the one shown now at its current view, the others shown in this
    /// session at theirs.
    pub(crate) fn page_views(&self) -> impl Iterator<Item = (NodeId, (f64, f64, f64))> + '_ {
        let shown = (self.page, (self.view.cx, self.view.cy, self.view.zoom));
        self.page_views.iter().filter(|(p, _)| **p != self.page).map(|(p, v)| (*p, *v)).chain(std::iter::once(shown))
    }

    /// Take `views` as where their pages were left, and show `page` (or the page shown now) at
    /// its view. With one, the canvas keeps it instead of fitting the page when it gets its size.
    pub(crate) fn show_views(&mut self, page: Option<NodeId>, views: impl IntoIterator<Item = (NodeId, (f64, f64, f64))>) {
        self.page_views.extend(views);
        if let Some(page) = page {
            self.page = page;
        }
        match self.page_views.get(&self.page) {
            Some(&(cx, cy, zoom)) => {
                (self.view.cx, self.view.cy, self.view.zoom) = (cx, cy, zoom);
                self.fit_when_sized = false;
            }
            None => self.zoom_to_fit(),
        }
    }

    pub fn zoom_to_fit(&mut self) {
        match self.doc.page_content_bounds(self.page) {
            Some(b) => self.view.fit(b, 1.0),
            None => {
                self.view.zoom = 1.0;
                self.view.cx = self.view.vw / 2.0 - 100.0;
                self.view.cy = self.view.vh / 2.0 - 100.0;
            }
        }
    }

    /// The layer the focus view shows, while it exists on the current page.
    pub fn focused(&self) -> Option<NodeId> {
        self.focus.filter(|f| self.doc.page_of(*f) == Some(self.page))
    }

    /// Drop selected ids that no longer exist or aren't on the current page.
    pub fn clean_selection(&mut self) {
        let doc = self.doc.clone();
        let page = self.page;
        self.selection.retain(|id| doc.contains(*id) && doc.page_of(*id) == Some(page) && *id != page);
        let mut seen = BTreeSet::new();
        self.selection.retain(|id| seen.insert(*id));
        if let Some(te) = &self.text_edit
            && !doc.contains(te.id)
        {
            self.text_edit = None;
        }
        // Vector edit mode ends when its layer is gone (or no longer a vector, e.g. undone).
        if self.vector_edit.as_mut().is_some_and(|ve| doc.page_of(ve.id) != Some(page) || !ve.clamp_doc(&doc)) {
            self.vector_edit = None;
        }
        // A moved rotation origin lasts as long as its selection.
        if self.rotation_origin.as_ref().is_some_and(|o| o.ids != self.selection) {
            self.rotation_origin = None;
        }
        // So does the last duplicate (undo reuses ids: a new layer could take a copy's).
        if self.last_duplicate.as_ref().is_some_and(|d| !d.is_selection(&self.selection)) {
            self.last_duplicate = None;
        }
    }
}

#[cfg(test)]
mod undo_budget_tests {
    use super::*;

    #[test]
    fn the_oldest_undo_steps_go_first_past_the_touched_layer_budget() {
        let doc = Arc::new(Document::new("x"));
        let page = doc.first_page().unwrap();
        let mut h = History { limit: 1000, ..Default::default() };
        let mut snapshots = Vec::new();
        for i in 0..5 {
            let before = Arc::new(Document::new(&format!("step {i}")));
            h.touched.insert(Arc::as_ptr(&before) as usize, 40);
            h.undo.push(HistoryEntry { label: format!("step {i}"), doc: before.clone(), selection: vec![], page });
            snapshots.push(before);
        }
        h.trim_to(100);
        let labels: Vec<&str> = h.undo.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["step 3", "step 4"], "two steps of 40 fit in 100, the oldest went first");
        assert_eq!(h.touched.len(), 2, "what was dropped is forgotten");
        // One step over the budget on its own stays: it is the newest.
        h.trim_to(10);
        assert_eq!(h.undo.len(), 1);
        assert_eq!(h.undo[0].label, "step 4");
    }
}
