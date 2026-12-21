// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use super::import_ids::Renames;
use super::load::{
    ext, file_stem, import_summary, load_path, load_path_with_budget, load_with, read, rest_images, sibling_variables, variables_param,
};
use super::*;

/// How many files File ▸ Open recent keeps.
pub const MAX_RECENT: usize = 20;

/// Put `path` at the top of the recent files.
pub(super) fn remember(s: &mut Session, path: &str) {
    let r = &mut s.prefs.recent_files;
    r.retain(|p| p != path);
    r.insert(0, path.to_string());
    r.truncate(MAX_RECENT);
}

/// Take the recent files `drop` picks off the list, noting them as forgotten.
fn forget(s: &mut Session, drop: impl Fn(&String) -> bool) {
    let (gone, kept): (Vec<_>, _) = std::mem::take(&mut s.prefs.recent_files).into_iter().partition(|r| drop(r));
    s.prefs.recent_files = kept;
    s.prefs.forgotten_recents.extend(gone);
}

pub(super) fn open_recent(s: &mut Session, p: &Value) -> Result<Value> {
    use crate::file_access::{Access, allow, allowed};
    const CMD: &str = "file.openRecent";
    // Confined to automation roots, the recent files outside them are never listed, opened, removed
    // or named: `index` counts the files listed.
    let listed = |r: &String| allowed(r, Access::Read);
    if p.get("clear").and_then(Value::as_bool) == Some(true) {
        forget(s, listed);
    }
    if let Some(gone) = string(p, "remove") {
        forget(s, |r| *r == gone && listed(r));
    }
    let path = match (string(p, "path"), num(p, "index")) {
        (Some(path), _) => {
            allow(&path, Access::Read)?;
            Some(path)
        }
        (None, Some(_)) => {
            let i = req_index(CMD, p, "index")?;
            Some(s.prefs.recent_files.iter().filter(|r| listed(r)).nth(i).cloned().ok_or_else(|| bad(CMD, "no such recent file"))?)
        }
        _ => None,
    };
    if let Some(path) = path {
        if !crate::file_access::exists(&path) {
            forget(s, |r| *r == path);
            return Err(bad(CMD, format!("{path} no longer exists")));
        }
        return open(s, &json!({"path": path, "higherFigLimits": boolean(p, "higherFigLimits").unwrap_or(false)}));
    }
    let files: Vec<Value> = s
        .prefs
        .recent_files
        .iter()
        .filter(|r| listed(r))
        .map(|r| {
            let name = std::path::Path::new(r).file_name().map_or_else(|| r.clone(), |f| f.to_string_lossy().into_owned());
            json!({"path": r, "name": name, "exists": crate::file_access::exists(r)})
        })
        .collect();
    Ok(json!({"files": files}))
}

pub(crate) fn open(s: &mut Session, p: &Value) -> Result<Value> {
    let variables = variables_param("file.open", p, false)?;
    if string(p, "path").is_none()
        && let Some(d) = string(p, "data")
    {
        return prepare_open_data(&d, p, variables.as_ref())?.install(s);
    }
    let path = req_string("file.open", p, "path")?;
    crate::file_access::allow(&path, crate::file_access::Access::Read)?;
    if let Some(result) = open_existing(s, &path, boolean(p, "reload").unwrap_or(false)) {
        return result;
    }
    let plain = variables.is_none() && !boolean(p, "higherFigLimits").unwrap_or(false);
    if let Some(read) = plain.then(|| s.read_ahead.opened.remove(&path)).flatten() {
        let mut read = read?;
        // Tabs are numbered in the order they open, not in the order they were read.
        read.doc.assign_new_uid();
        return read.install(s);
    }
    prepare_open_path(path, variables.as_ref(), boolean(p, "higherFigLimits").unwrap_or(false))?.install(s)
}

fn open_existing(s: &mut Session, path: &str, reload: bool) -> Option<Result<Value>> {
    let i = s.docs.iter().position(|d| d.path.as_deref().is_some_and(|p| crate::file_access::same_file(p, path)))?;
    Some(switch_to_existing(s, path, i, reload))
}

fn switch_to_existing(s: &mut Session, path: &str, i: usize, reload: bool) -> Result<Value> {
    s.active = i;
    remember(s, path);
    let stale = s.ds()?.on_disk.as_ref().is_some_and(|read| crate::library::stat(path).ok().as_ref() != Some(read));
    if !reload {
        return Ok(if stale { json!({"index": i, "stale": true}) } else { json!({"index": i}) });
    }
    if s.ds()?.is_dirty() {
        return Err(EngineError::Disabled(
            "file.open".into(),
            "the open copy has unsaved changes: save them, or Revert to saved to drop them".into(),
        ));
    }
    if s.live().doc_uid.is_some() {
        return Err(EngineError::Disabled("file.open".into(), "leave the live session before reading the file again".into()));
    }
    revert(s)?;
    Ok(json!({"index": i, "reloaded": true}))
}

/// A file opened and settled independently of the editor session.
pub struct PreparedOpen {
    doc: DocState,
    path: Option<String>,
    message: Option<String>,
    result: Value,
}

impl PreparedOpen {
    /// Read and decode a fresh file. Reloading an existing tab uses the synchronous command.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read(p: &Value) -> Result<Self> {
        crate::cmd::refuse_unknown_params("file.open", p)?;
        let variables = variables_param("file.open", p, false)?;
        if string(p, "path").is_none()
            && let Some(data) = p.get("data").and_then(Value::as_str)
        {
            return prepare_open_data(data, p, variables.as_ref());
        }
        let path = req_string("file.open", p, "path")?;
        prepare_open_path(path, variables.as_ref(), boolean(p, "higherFigLimits").unwrap_or(false))
    }

    /// Install a worker result through the normal open command bookkeeping. A tab opened for
    /// the same path in the meantime wins, including when it has unsaved work.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn apply(mut self, s: &mut Session, command: &str, p: &Value) -> Result<Value> {
        s.execute_with(command, p, move |s, _, _| {
            if let Some(path) = self.path.as_deref() {
                crate::file_access::allow(path, crate::file_access::Access::Read)?;
                if let Some(result) = open_existing(s, path, false) {
                    return result;
                }
            }
            // Window adoption observes the order in which tabs enter the live session.
            self.doc.assign_new_uid();
            self.install(s)
        })
    }

    fn install(self, s: &mut Session) -> Result<Value> {
        if let Some(path) = self.path {
            remember(s, &path);
        }
        if self.message.is_some() {
            s.message = self.message;
        }
        let restore_view = self.doc.path.is_some();
        s.docs.push(self.doc);
        s.active = s.docs.len() - 1;
        if restore_view {
            s.restore_view();
        }
        let mut out = self.result;
        out["index"] = json!(s.active);
        Ok(out)
    }
}

/// Files read and decoded before the command that opens them runs, away from the UI thread:
/// `file.open`, `file.recover` and `collab.recoverFile` take theirs from here instead of reading
/// it again ([`Session::read_ahead`]). Each is used once.
#[derive(Default)]
pub struct ReadAhead {
    opened: std::collections::HashMap<String, Result<PreparedOpen>>,
    recovered: std::collections::HashMap<String, Result<lantern_fig_format::Loaded>>,
}

impl ReadAhead {
    /// Read the document at `path` for `file.open`.
    pub fn read_document(&mut self, path: &str) {
        if !self.opened.contains_key(path) {
            let read = crate::guard::run("file.open", || prepare_open_path(path.to_string(), None, false));
            self.opened.insert(path.to_string(), read);
        }
    }

    /// Read the recovery copy at `path` for `file.recover`.
    pub fn read_recovery(&mut self, path: &str) {
        if !self.recovered.contains_key(path) {
            let read = crate::guard::run("file.recover", || super::recovered(path));
            self.recovered.insert(path.to_string(), read);
        }
    }

    /// The recovery copy at `path`: as read before, else read now.
    pub(crate) fn recovered(&mut self, path: &str) -> Result<lantern_fig_format::Loaded> {
        self.recovered.remove(path).unwrap_or_else(|| super::recovered(path))
    }

    /// How many files it holds.
    pub fn len(&self) -> usize {
        self.opened.len() + self.recovered.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn prepare_open_path(path: String, variables: Option<&Value>, higher: bool) -> Result<PreparedOpen> {
    // Stamped before reading: a change made during the read makes the next save refuse.
    crate::file_access::allow(&path, crate::file_access::Access::Read)?;
    let on_disk = crate::library::stat(&path).ok();
    let (loaded, rest, retryable) = load_path_with_budget(&path, variables, higher)?;
    let native = !rest && matches!(ext(&path).as_str(), lantern_fig_format::EXTENSION | lantern_fig_format::LEGACY_EXTENSION | "json");
    let warnings = rest || matches!(ext(&path).as_str(), "svg" | "penpot");
    let message = ((native || warnings) && !loaded.issues.is_empty()).then(|| match loaded.issues.as_slice() {
        [one] => format!("{}: {one}", file_stem(&path)),
        more => format!("{}: {} problems were repaired or left out while opening it, e.g. {}", file_stem(&path), more.len(), more[0]),
    });
    let result = open_result(&loaded, warnings, retryable);
    let images_left_out = if native { loaded.images_past_budget } else { 0 };
    let mut doc = DocState::new(loaded.doc, native.then(|| path.clone()))
        .with_versions(loaded.versions)
        .with_branches(loaded.branches)
        .with_carried(loaded.carried)
        .with_images_left_in_file(&path, images_left_out);
    doc.on_disk = on_disk.filter(|_| native);
    doc.repaired_file = native && loaded.repaired;
    Ok(PreparedOpen { doc, path: Some(path), message, result })
}

fn open_result(loaded: &lantern_fig_format::Loaded, warnings: bool, retryable: bool) -> Value {
    let mut out = json!({"summary": import_summary(&loaded.doc)});
    out[if warnings { "warnings" } else { "repairs" }] = json!(loaded.issues);
    if retryable {
        out["retryWithHigherFigLimits"] = json!(true);
    }
    out
}

/// An external replacement that could not be loaded. A new stamp or a successful refresh clears
/// it; the desktop schedules `retry_at` even when the file's stamp stays unchanged.
#[derive(Clone, Debug)]
pub struct RefreshFailure {
    /// The failed destination; a changed Save as path starts a separate failure.
    pub path: String,
    /// The replacement that failed, distinct from the document's saved baseline; none when the
    /// file itself couldn't be read (missing, moved or access denied).
    pub stamp: Option<crate::file_access::Stamp>,
    /// What to report once for this file and replacement, while logging each failed attempt.
    pub message: String,
    /// Monotonic deadline for the next automatic attempt; explicit refresh bypasses it.
    pub retry_at: web_time::Instant,
}

/// External saves are a new saved baseline, never an edit or the end of a preview. Prepare all
/// replacements before touching tabs, preserve local work, and bound automatic failure retries.
pub(super) fn refresh(s: &mut Session, p: &Value) -> Result<Value> {
    let automatic = p.get("automatic").and_then(Value::as_bool) == Some(true);
    let now = web_time::Instant::now();
    let retry_at = now.checked_add(std::time::Duration::from_secs(30)).unwrap_or(now);
    let mut refreshed = Vec::new();
    let mut errors = Vec::new();
    let mut replacements = Vec::new();
    let mut failures = Vec::new();
    for i in 0..s.docs.len() {
        let Some(ds) = s.docs.get(i) else { continue };
        let (Some(path), Some(was)) = (&ds.path, &ds.on_disk) else {
            failures.push((i, None));
            continue;
        };
        let stamp = match crate::library::stat(path) {
            Ok(stamp) => stamp,
            Err(e) => {
                // Keep a retryable failure: the user hears of it once, and recovery is noticed.
                let previous = ds.refresh_failure.as_ref().filter(|f| f.path == *path && f.stamp.is_none());
                if automatic && previous.is_some_and(|f| f.retry_at > now) {
                    continue;
                }
                let message = format!("{} couldn't be refreshed: {e}", file_stem(path));
                errors.push(message.clone());
                failures.push((i, Some(RefreshFailure { path: path.clone(), stamp: None, message, retry_at })));
                continue;
            }
        };
        if stamp == *was {
            failures.push((i, None));
            continue;
        }
        let previous = ds.refresh_failure.as_ref().filter(|f| f.path == *path && f.stamp.as_ref() == Some(&stamp));
        if ds.branch_of.is_some()
            || ds.interaction.is_some()
            || ds.text_edit.is_some()
            || ds.text_preview.is_some()
            || ds.preview.is_some()
            || s.live_of(ds.uid).doc_uid.is_some()
            // A background save is still to replace the file: the reload would replace the tab
            // under it and drop its undo history.
            || s.save_gates.iter().any(|(uid, gate)| *uid == ds.uid && gate.strong_count() > 0)
            || s.docs.iter().any(|b| b.branch_of.as_ref().is_some_and(|(uid, _)| *uid == ds.uid))
            // Undo/normalisation can copy the saved document without changing its contents.
            || (ds.is_dirty() && (ds.versions_changed || ds.doc != ds.saved_doc))
        {
            // Keep the warning's identity while busy, but never leave an expired deadline that
            // would make the desktop spin. Finishing the edit also triggers another check.
            let held = previous.cloned().map(|mut failure| {
                if failure.retry_at <= now {
                    failure.retry_at = retry_at;
                }
                failure
            });
            failures.push((i, held));
            continue;
        }
        if automatic && previous.is_some_and(|f| f.retry_at > now) {
            continue;
        }
        let loaded = match load_path(path, None).and_then(|(loaded, rest)| {
            if !rest && loaded.issues.is_empty() && loaded.images_past_budget == 0 {
                Ok(loaded)
            } else {
                // An incomplete or damaged replacement must never become the saved baseline.
                Err(EngineError::Other(format!("{} couldn't be refreshed: the replacement file is incomplete or damaged", file_stem(path))))
            }
        }) {
            Ok(loaded) => loaded,
            Err(e) => {
                let message = e.to_string();
                errors.push(message.clone());
                failures.push((i, Some(RefreshFailure { path: path.clone(), stamp: Some(stamp), message, retry_at })));
                continue;
            }
        };
        // A writer still replacing this file: retry on the next notification.
        if crate::library::stat(path).ok().as_ref() != Some(&stamp) {
            failures.push((i, None));
            continue;
        }
        let mut replacement = DocState::new(loaded.doc, Some(path.clone()))
            .with_versions(loaded.versions)
            .with_branches(loaded.branches)
            .with_carried(loaded.carried);
        replacement.uid = ds.uid;
        replacement.disk_saves = ds.disk_saves;
        replacement.revision = ds.revision.wrapping_add(1);
        replacement.view = ds.view.clone();
        replacement.view_from_prefs = ds.view_from_prefs;
        replacement.page_views = ds.page_views.clone();
        replacement.fit_when_sized = ds.fit_when_sized;
        if replacement.doc.pages.contains(&ds.page) {
            replacement.page = ds.page;
        }
        replacement.selection = ds.selection.clone();
        replacement.clean_selection();
        replacement.on_disk = Some(stamp);
        refreshed.push(ds.uid);
        replacements.push((i, replacement));
    }
    // Parsing and settlement of every replacement happen before changing any tab, so the panic
    // guard can leave the session untouched even when a later file fails unexpectedly.
    for (i, failure) in failures {
        if let Some(slot) = s.docs.get_mut(i) {
            slot.refresh_failure = failure;
        }
    }
    for (i, replacement) in replacements {
        if let Some(slot) = s.docs.get_mut(i) {
            *slot = replacement;
        }
    }
    Ok(json!({"refreshed": refreshed, "errors": errors}))
}

/// Replace the active tab's document with its file as saved (`file.revert`, `file.open {reload}`).
pub(super) fn revert(s: &mut Session) -> Result<()> {
    let path = s.ds()?.path.clone().ok_or_else(|| EngineError::Disabled("file.revert".into(), "the file was never saved".into()))?;
    super::cancel_saves(s, s.ds()?.uid);
    // Stamped before reading: a change made during the read makes the next save refuse.
    let on_disk = crate::library::stat(&path).ok();
    let (loaded, _) = load_path(&path, None)?;
    let i = s.active;
    let uid = s.ds()?.uid;
    if let Some(slot) = s.docs.get_mut(i) {
        *slot = DocState::new(loaded.doc, Some(path.clone()))
            .with_versions(loaded.versions)
            .with_branches(loaded.branches)
            .with_carried(loaded.carried)
            .with_images_left_in_file(&path, loaded.images_past_budget);
        slot.on_disk = on_disk;
        slot.repaired_file = loaded.repaired;
    }
    // Edits on its branch tabs are reverted too.
    crate::branches::close_tabs(s, uid, None);
    Ok(())
}

/// Prepare a file supplied as base64. It opens as a new unsaved document.
fn prepare_open_data(data: &str, p: &Value, variables: Option<&Value>) -> Result<PreparedOpen> {
    let name = req_string("file.open", p, "name")?;
    let data = data.split_once(',').map_or(data, |(_, b)| b);
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.trim()).map_err(|e| bad("file.open", e.to_string()))?;
    let (loaded, rest, retryable) =
        load_with(&bytes, &name, variables, &lantern_fig_format::rest::no_images, boolean(p, "higherFigLimits").unwrap_or(false))?;
    let warnings = rest || matches!(ext(&name).as_str(), "svg" | "penpot");
    let result = open_result(&loaded, warnings, retryable);
    let mut doc = DocState::new(loaded.doc, None).with_versions(loaded.versions).with_branches(loaded.branches).with_carried(loaded.carried);
    if !rest && lantern_fig_format::is_native_extension(&ext(&name)) {
        doc.picked_native_name = std::path::Path::new(&name).file_name().and_then(std::ffi::OsStr::to_str).map(str::to_owned);
    }
    Ok(PreparedOpen { doc, path: None, message: None, result })
}

/// The document state an editor import was admitted against. Only the fields import reads are
/// copied, so its worker has no access to the live session, undo stack or network.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub struct ImportDestination {
    uid: u64,
    revision: u64,
    doc: Arc<Document>,
    page: NodeId,
    center: (f64, f64),
}

#[cfg(not(target_arch = "wasm32"))]
impl ImportDestination {
    pub fn new(ds: &DocState, page: NodeId) -> Self {
        Self { uid: ds.uid, revision: ds.revision, doc: ds.doc.clone(), page, center: (ds.view.cx, ds.view.cy) }
    }

    pub fn current(&self, ds: &DocState) -> bool {
        ds.uid == self.uid && ds.revision == self.revision && Arc::ptr_eq(&ds.doc, &self.doc)
    }

    pub fn prepare(self, params: &Value) -> Result<ImportedEdit> {
        crate::cmd::refuse_unknown_params("file.import", params)?;
        let mut work = Session::empty();
        let mut tab = DocState::new(Document::new(""), None);
        tab.doc = self.doc.clone();
        tab.page = self.page;
        (tab.view.cx, tab.view.cy) = self.center;
        let revision = tab.revision;
        work.docs.push(tab);
        let result = import(&mut work, params)?;
        let tab = work.docs.remove(0);
        let changed_selection = tab.revision != revision;
        let selection = id(&result, "id").map(|_| (tab.selection, changed_selection));
        let doc = tab.doc;
        let mut normalized = doc.clone();
        if !Arc::ptr_eq(&doc, &self.doc) {
            crate::normalize(Arc::make_mut(&mut normalized), &self.doc);
        }
        Ok(ImportedEdit { base: self, doc, normalized, result, message: work.message, selection })
    }
}

/// A staged import. The normal command transaction checks the imported edit, then installs the
/// normalized document before recording one undo step.
#[cfg(not(target_arch = "wasm32"))]
pub struct ImportedEdit {
    base: ImportDestination,
    doc: Arc<Document>,
    normalized: Arc<Document>,
    result: Value,
    message: Option<String>,
    selection: Option<(Vec<NodeId>, bool)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ImportedEdit {
    pub fn apply(self, s: &mut Session, params: &Value) -> Result<Value> {
        let Self { base, doc, normalized, result, message, selection } = self;
        let stale = || EngineError::Disabled("file.import".into(), "the destination document changed".into());
        if !base.current(s.ds()?) || s.page()? != base.page {
            return Err(stale());
        }
        s.execute_staged_import(params, normalized, move |s| {
            if !base.current(s.ds()?) || s.page()? != base.page {
                return Err(stale());
            }
            s.ds_mut()?.doc = doc;
            if let Some((selection, used_set_selection)) = selection {
                if used_set_selection {
                    s.set_selection(selection);
                } else {
                    s.ds_mut()?.selection = selection;
                }
            }
            if let Some(message) = message {
                s.message = Some(message);
            }
            Ok(result)
        })
    }
}

pub(super) fn import(s: &mut Session, p: &Value) -> Result<Value> {
    let path = string(p, "path");
    let variables = variables_param("file.import", p, false)?;
    let (bytes, name) = if let Some(path) = &path {
        (read(path)?, path.clone())
    } else if let Some(d) = string(p, "data") {
        let d = d.split_once(',').map(|(_, b)| b.to_string()).unwrap_or(d);
        (
            base64::engine::general_purpose::STANDARD.decode(d.trim()).map_err(|e| bad("file.import", e.to_string()))?,
            string(p, "name").unwrap_or_else(|| "import.png".into()),
        )
    } else {
        return Err(bad("file.import", "pass `path` or `data`"));
    };
    let page = s.page()?;
    let (x, y) = (num(p, "x"), num(p, "y"));
    let center = s.ds().map(|d| (d.view.cx, d.view.cy)).unwrap_or((0.0, 0.0));
    match ext(&name).as_str() {
        "svg" => {
            let doc = s.doc_mut()?;
            let (x, y) = (x.unwrap_or(center.0), y.unwrap_or(center.1));
            let imported =
                lantern_fig_svg::import_svg_with_notes(doc, &bytes, page, x, y, &file_stem(&name)).map_err(|e| EngineError::Other(e.to_string()))?;
            let id = imported.frame;
            // Centred on the point (a paste lands in the middle of the view).
            if boolean(p, "center").unwrap_or(false)
                && let Some(n) = doc.node_mut(id)
            {
                n.transform = lantern_fig_geom::Affine::translate(((x - n.width / 2.0).round(), (y - n.height / 2.0).round()));
            }
            s.set_selection(vec![id]);
            let mut out = json!({"id": id});
            if !imported.notes.is_empty() {
                out["warnings"] = json!(imported.notes);
            }
            Ok(out)
        }
        lantern_fig_format::EXTENSION | lantern_fig_format::LEGACY_EXTENSION | "json" | "fig" | "jam" | "sketch" | "penpot" | "xd" => {
            let resolver = path.as_deref().map(rest_images);
            let images: lantern_fig_format::rest::ImageResolver = match &resolver {
                Some(r) => r,
                None => &lantern_fig_format::rest::no_images,
            };
            let sibling = if variables.is_none() { path.as_deref().and_then(sibling_variables) } else { None };
            let higher = boolean(p, "higherFigLimits").unwrap_or(false);
            let (other, rest, retryable) = load_with(&bytes, &name, variables.as_ref().or(sibling.as_ref()), images, higher)?;
            let summary = import_summary(&other.doc);
            let pages = append_pages(s.doc_mut()?, &other.doc)?;
            if !other.issues.is_empty() {
                s.message = Some(match other.issues.as_slice() {
                    [one] => format!("{}: {one}", file_stem(&name)),
                    more => format!("{}: {} import warnings; first: {}", file_stem(&name), more.len(), more[0]),
                });
            }
            let mut out = json!({"pages": pages, "summary": summary});
            if rest || !other.issues.is_empty() {
                out["warnings"] = json!(other.issues);
            }
            if retryable {
                out["retryWithHigherFigLimits"] = json!(true);
            }
            Ok(out)
        }
        _ => {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            crate::cmd::create::place_image(
                s,
                &json!({"data": b64, "x": x.unwrap_or(center.0), "y": y.unwrap_or(center.1), "name": file_stem(&name)}),
            )
        }
    }
}

/// Append `other`'s pages (with their settings and flows, its images, styles and variables) to
/// `doc`. Ids are remapped across all pages at once, so instances keep their main, instance layers
/// their source and interactions and flows their targets wherever those are. Styles, variables and
/// collections the document already has (the same under the same id, as when a file comes in
/// again) and library copies are shared; others whose id the document uses for something else get
/// new ids, and what comes in names them by those ([`Renames`]).
pub(super) fn append_pages(doc: &mut Document, other: &Document) -> Result<Vec<NodeId>> {
    let renames = Renames::new(doc, other);
    let renamed;
    let other = if renames.is_empty() {
        other
    } else {
        renamed = renames.applied(other);
        &renamed
    };
    for (k, v) in &other.images {
        doc.images.entry(k.clone()).or_insert_with(|| v.clone());
    }
    for st in &other.styles {
        if !doc.styles.iter().any(|s| s.id == st.id) {
            doc.styles.push(st.clone());
        }
    }
    let have: std::collections::BTreeSet<String> = doc.variables.collections.iter().map(|c| c.id.clone()).collect();
    doc.variables.collections.extend(other.variables.collections.iter().filter(|c| !have.contains(&c.id)).cloned());
    let have: std::collections::BTreeSet<String> = doc.variables.variables.iter().map(|v| v.id.clone()).collect();
    doc.variables.variables.extend(other.variables.variables.iter().filter(|v| !have.contains(&v.id)).cloned());
    let mut map = std::collections::BTreeMap::new();
    for pg in &other.pages {
        for id in other.subtree(*pg).into_iter().skip(1) {
            map.insert(id, doc.alloc_id());
        }
    }
    // Library copies a .fig import keeps (cached definitions) have no library record to follow:
    // the layers of its store come along into the store of `doc`. Recorded copies are left to
    // `merge_store`, which shares them with copies `doc` already has.
    let cached: Vec<NodeId> = other
        .library_store()
        .and_then(|s| other.node(s))
        .map(|s| s.children.iter().copied().filter(|root| other.libraries.import_of(*root).is_none()).collect())
        .unwrap_or_default();
    for root in &cached {
        for id in other.subtree(*root) {
            map.insert(id, doc.alloc_id());
        }
    }
    let mut new_pages = Vec::new();
    for pg in &other.pages {
        let Some(pn) = other.node(*pg) else { continue };
        let np = doc.add_page(&pn.name);
        let mut kind = pn.kind.clone();
        if let NodeKind::Page { flows, .. } = &mut kind {
            flows.retain_mut(|f| map.get(&f.start).map(|n| f.start = *n).is_some());
        }
        if let Some(n) = doc.node_mut(np) {
            n.kind = kind;
        }
        for c in &pn.children {
            let nodes: Vec<Node> = other.subtree(*c).into_iter().filter_map(|i| other.node(i).cloned()).collect();
            doc.paste_nodes(&nodes, &map, *c, np, None)?;
        }
        new_pages.push(np);
    }
    if !cached.is_empty() {
        let store = doc.ensure_library_store();
        for root in &cached {
            let nodes: Vec<Node> = other.subtree(*root).into_iter().filter_map(|i| other.node(i).cloned()).collect();
            doc.paste_nodes(&nodes, &map, *root, store, None)?;
        }
    }
    for new in map.values() {
        let src = doc.node(*new).and_then(|n| n.source).and_then(|s| map.get(&s).copied());
        if let (Some(src), Some(n)) = (src, doc.node_mut(*new)) {
            n.source = Some(src);
        }
    }
    crate::library::merge_store(doc, other, &map)?;
    Ok(new_pages)
}


#[cfg(all(test, not(target_arch = "wasm32")))]
mod staged_import_tests {
    use super::*;

    #[test]
    fn staged_import_matches_the_command_and_has_one_undo_step() {
        let params = svg_params();
        let mut staged = Session::new();
        let mut direct = Session::new();
        let before = staged.ds().unwrap().doc.clone();
        let target = ImportDestination::new(staged.ds().unwrap(), staged.page().unwrap());
        let edit = target.prepare(&params).unwrap();
        assert!(Arc::ptr_eq(&before, &staged.ds().unwrap().doc));

        assert_eq!(edit.apply(&mut staged, &params).unwrap(), direct.execute("file.import", &params).unwrap());
        assert_eq!(staged.doc().unwrap(), direct.doc().unwrap());
        assert_eq!(staged.selection(), direct.selection());
        assert_eq!(staged.undo_depth().0, 1);
        staged.undo().unwrap();
        assert_eq!(staged.doc().unwrap(), before.as_ref());
    }

    #[test]
    fn staged_import_is_dropped_after_the_destination_is_edited() {
        let params = svg_params();
        let mut session = Session::new();
        let target = ImportDestination::new(session.ds().unwrap(), session.page().unwrap());
        let edit = target.prepare(&params).unwrap();
        session.execute("shape.rectangle", &json!({"width": 20, "height": 20})).unwrap();
        let after_edit = session.ds().unwrap().doc.clone();

        assert!(edit.apply(&mut session, &params).is_err());
        assert!(Arc::ptr_eq(&after_edit, &session.ds().unwrap().doc));
        assert_eq!(session.undo_depth().0, 1);
    }

    fn svg_params() -> Value {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10"/></svg>"#;
        json!({"name": "Import.svg", "data": base64::engine::general_purpose::STANDARD.encode(svg), "x": 0, "y": 0})
    }
}
