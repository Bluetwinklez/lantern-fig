// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use super::{
    AUTOSAVE_SECS, Arc, DialogFuture, FigApp, OsStr, Path, PathBuf, PendingDialog, PickFuture, Picked, Poll,
    RepaintWaker, Services, TaskContext, Value, Waker, dialogs, i18n, json, repaint_in, windows,
};
#[cfg(not(target_arch = "wasm32"))]
use super::{AUTO_SAVE_RETRY_SECS, AUTO_SAVE_SECS};
use crate::{Delivery, PendingRepairSave, PendingSaveConflict};
use lantern_fig_engine::cmd::file::FileSnapshot;
use lantern_fig_engine::file_access::{self, Roots};
use lantern_fig_format::{EXTENSION, LEGACY_EXTENSION, is_native_extension};

impl FigApp {
    pub fn save_as_dialog(&mut self) {
        if self.services.downloads() {
            self.save_download(None, true);
            return;
        }
        let Ok(doc) = self.session.doc() else { return };
        let original = self.session.docs.get(lantern_fig_engine::branches::file_tab(&self.session))
            .and_then(|ds| ds.recovery_origin.as_ref())
            .map(|origin| Path::new(&origin.path))
            .filter(|path| path.extension().and_then(OsStr::to_str).is_some_and(is_native_extension));
        let name = original.and_then(Path::file_name).and_then(OsStr::to_str).map_or_else(
            || format!("{}.{EXTENSION}", doc.name),
            str::to_owned,
        );
        let folder = original.and_then(Path::parent).map(Path::to_path_buf);
        let exts = [EXTENSION, LEGACY_EXTENSION, "fig"];
        let roots = file_access::current();
        self.start_dialog(
            |services| services.pick_save_in(i18n::tr("Save as"), &name, &exts, folder.as_deref()),
            true,
            move |app, mut p| {
                if p.extension().is_none_or(OsStr::is_empty) {
                    if !p.set_extension(EXTENSION) {
                        app.toast(i18n::tr("Use the .lfig, .figcraft, or .fig extension."));
                        return;
                    }
                    // This name wasn't confirmed by the system dialog: don't replace an existing file.
                    match p.try_exists() {
                        Ok(false) => {}
                        Ok(true) => {
                            app.toast(i18n::tr("A .lfig file with this name already exists. Choose its full name to confirm replacement."));
                            return;
                        }
                        Err(e) => {
                            app.toast(e.to_string());
                            return;
                        }
                    }
                } else if !p.extension().and_then(OsStr::to_str).is_some_and(|e| is_native_extension(e) || e.eq_ignore_ascii_case("fig")) {
                    app.toast(i18n::tr("Use the .lfig, .figcraft, or .fig extension."));
                    return;
                }
                file_access::confined(roots.as_ref(), || app.save_to_picked_path(p.to_string_lossy().into_owned()));
            },
        );
    }

    pub(crate) fn offer_conflict_save_as(&mut self, uid: u64, roots: Option<Arc<Roots>>) {
        self.pending_save_conflict = Some(PendingSaveConflict { uid, roots });
    }

    pub(crate) fn show_save_conflict(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.pending_save_conflict else { return };
        let Some(i) = self.session.docs.iter().position(|d| d.uid == pending.uid) else {
            self.pending_save_conflict = None;
            return;
        };
        if !self.shows(pending.uid) {
            return;
        }
        let response = egui::Modal::new(egui::Id::unique("save_conflict")).show(ctx, |ui| {
            ui.set_width((ui.ctx().content_rect().width() - 32.0).clamp(0.0, 420.0));
            ui.heading(i18n::tr("Save conflict"));
            ui.label(&self.session.docs[i].doc.name);
            ui.label(i18n::tr("This file changed on disk or is being saved elsewhere. Save your changes to another file."));
            ui.horizontal_wrapped(|ui| {
                let save_as = ui.button(i18n::tr("Save as")).clicked();
                let cancel = ui.button(i18n::tr("Cancel")).clicked();
                (save_as, cancel)
            })
            .inner
        });
        let (save_as, cancel) = response.inner;
        if (save_as || cancel || response.should_close()) && let Some(pending) = self.pending_save_conflict.take() {
            if save_as {
                let previous = std::mem::replace(&mut self.session.active, i);
                file_access::confined(pending.roots.as_ref(), || self.save_as_dialog());
                self.session.active = previous;
            }
            ctx.request_repaint();
        }
    }

    pub(crate) fn save_to_picked_path(&mut self, path: String) {
        if Path::new(&path).extension().and_then(OsStr::to_str).is_some_and(|ext| ext.eq_ignore_ascii_case("fig")) {
            if let Some(r) = self.run("file.export", json!({"path": path, "format": "fig"})) {
                dialogs::file_saved(self, &r);
            }
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if crate::control_async::spawn_ui_save(self, Some(&path), false) {
            return;
        }
        if let Some(r) = self.run("file.saveAs", json!({"path": path, "overwrite": true, "confirmRepair": true})) {
            dialogs::file_saved(self, &r);
        }
    }

    /// Save by handing the file over as a download. `keep`: the name a Save of a host-opened
    /// document keeps. `new_name` uses the document's own name for Save As. A host that confirms
    /// what it stores leaves the file unsaved until it answers ([`Delivery::Pending`]).
    fn save_download(&mut self, keep: Option<&str>, new_name: bool) {
        let Some(r) = self.run("file.saveAs", json!({"data": true, "newName": new_name})) else { return };
        let name = keep.unwrap_or_else(|| r["name"].as_str().unwrap_or_default()).to_string();
        match self.deliver_document(&name, &r) {
            Delivery::Saved => {
                self.run("file.markSaved", json!({}));
                dialogs::file_saved(self, &r);
            }
            Delivery::Pending => self.toast(i18n::trf("Saving {name}…", &[("name", &name)])),
            Delivery::Refused => {}
        }
    }

    /// [`download`](Self::download) for the document's own file (`file.saveAs {data: true}`'s
    /// result), through [`Services::deliver_document`] with the file as it is now.
    fn deliver_document(&mut self, name: &str, result: &Value) -> Delivery {
        use base64::Engine as _;
        let bytes = result["data"].as_str().and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok());
        let file = self.session.docs.get(lantern_fig_engine::branches::file_tab(&self.session)).map(FileSnapshot::of);
        let delivery = match (bytes, file) {
            (Some(bytes), Some(file)) => self.services.deliver_document(name, &bytes, file),
            _ => Delivery::Refused,
        };
        if delivery == Delivery::Refused {
            self.toast(i18n::trf("Couldn't download {name}", &[("name", &name)]));
        }
        delivery
    }

    /// The host stored the document file handed over as `file` under `name`
    /// ([`Delivery::Pending`]): the document is saved as of then, and edits made since stay
    /// unsaved. Nothing changes for a tab closed, saved or reverted meanwhile.
    pub fn document_stored(&mut self, name: &str, file: FileSnapshot) {
        let result = file.with_font_warning(json!({"name": name}));
        if file.delivered(&mut self.session) {
            dialogs::file_saved(self, &result);
        }
    }

    /// The host didn't store the document file handed over under `name` ([`Delivery::Pending`]),
    /// for the reason `why`: the document keeps its unsaved changes, and the user is told.
    pub fn document_not_stored(&mut self, name: &str, why: &str) {
        self.show_error(i18n::trf("{name} wasn't saved: {why}", &[("name", &name), ("why", &why)]));
    }

    /// [`save`](Self::save), writing a native file on another thread so a large one doesn't
    /// freeze the window (Save in the menu and its shortcut).
    pub fn save_in_background(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if crate::control_async::spawn_ui_save(self, None, false) {
            return;
        }
        self.save();
    }

    pub(crate) fn ask_before_replacing_repaired_file(&mut self) -> bool {
        let tab = lantern_fig_engine::branches::file_tab(&self.session);
        let Some(ds) = self.session.docs.get(tab).filter(|d| d.has_repaired_file()) else { return false };
        let Some(path) = ds.path.as_ref().filter(|path| is_document_file(path)) else { return false };
        if self.ui.repair_save.is_none() {
            self.ui.repair_save = Some(PendingRepairSave { uid: ds.uid, path: path.clone(), roots: lantern_fig_engine::file_access::current() });
        }
        true
    }

    pub(crate) fn show_repair_save(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.ui.repair_save else { return };
        let Some(i) = self
            .session
            .docs
            .iter()
            .position(|d| d.uid == pending.uid && d.path.as_ref() == Some(&pending.path) && d.has_repaired_file())
        else {
            self.ui.repair_save = None;
            ctx.request_repaint();
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        let can_save = !self.async_control.has_in_flight();
        #[cfg(target_arch = "wasm32")]
        let can_save = true;
        let response = egui::Modal::new(egui::Id::unique("repair_save")).show(ctx, |ui| {
            ui.set_width((ui.ctx().content_rect().width() - 32.0).clamp(0.0, 420.0));
            ui.heading(i18n::tr("Replace the original file?"));
            ui.label(&pending.path);
            ui.label(i18n::tr("This file was repaired when it opened. Saving here will replace the original."));
            ui.horizontal_wrapped(|ui| {
                let cancel = ui.button(i18n::tr("Cancel")).clicked();
                let save = ui.add_enabled(can_save, egui::Button::new(i18n::tr("Save"))).clicked();
                (cancel, save)
            })
            .inner
        });
        let (cancel, save) = response.inner;
        if (cancel || save || response.should_close())
            && let Some(pending) = self.ui.repair_save.take()
        {
            if save {
                let previous = std::mem::replace(&mut self.session.active, i);
                lantern_fig_engine::file_access::confined(pending.roots.as_ref(), || {
                    #[cfg(not(target_arch = "wasm32"))]
                    if crate::control_async::spawn_ui_save(self, None, true) {
                        return;
                    }
                    if let Some(r) = self.run("file.save", json!({"confirmRepair": true})) {
                        self.toast_saved(&r);
                    }
                });
                self.session.active = previous;
            }
            ctx.request_repaint();
        }
    }

    /// Says a save is done, and that the file's font record may be incomplete when the save warns so.
    pub(crate) fn toast_saved(&mut self, result: &Value) {
        if result["warnings"].as_array().is_some_and(|w| !w.is_empty()) {
            self.toast(i18n::tr(
                "Saved. Some fonts may be missing from the file's font record: text is bound to font variables in too many mode combinations.",
            ));
        } else {
            self.toast(i18n::tr("Saved"));
        }
    }

    pub fn save(&mut self) {
        if self.ask_before_replacing_repaired_file() {
            return;
        }
        // A branch tab saves its main file.
        let tab = lantern_fig_engine::branches::file_tab(&self.session);
        // A path ending in .fig is never saved over silently (a .fig destination is an export copy), nor is
        // one in another format (a Lantern Fig .json): Save asks for a native file.
        let native_path = self
            .session
            .docs
            .get(tab)
            .and_then(|d| d.path.as_deref())
            .is_some_and(|path| !Path::new(path).extension().and_then(OsStr::to_str).is_some_and(|e| !lantern_fig_format::is_native_extension(e)));
        if native_path {
            if let Some(r) = self.run("file.save", json!({})) {
                self.toast_saved(&r);
            }
        } else if let Some(name) = self.services.host_file().filter(|n| is_document_file(n)) {
            // A host-opened document is saved as the file the host gave: the host updates that file.
            self.save_download(Some(&name), false);
        } else if self.services.downloads() {
            self.save_download(None, false);
        } else {
            self.save_as_dialog();
        }
    }

    pub fn open_dialog(&mut self) {
        // Opening needs no file in front: it goes ahead even if that file closed meanwhile.
        self.pick_file(i18n::tr("Open"), &super::open_extensions(), false, |app, file| {
            #[cfg(not(target_arch = "wasm32"))]
            crate::pending_open::queue_file(app, "file.open", file);
            #[cfg(target_arch = "wasm32")]
            if app.run_user("file.open", file).is_some() {
                app.ui.home = false;
            }
        });
    }

    pub fn import_dialog(&mut self, place: bool) {
        let exts: &[&str] = if place {
            &["png", "jpg", "jpeg", "webp", "gif", "tif", "tiff", "heic", "heif", "avif"]
        } else {
            &["penpot", "svg", "png", "jpg", "jpeg", "webp", "gif", "tif", "tiff", "heic", "heif", "avif", EXTENSION, LEGACY_EXTENSION, "fig", "jam", "sketch", "xd"]
        };
        // Camera raw files place as the image they develop to; videos as a layer with a video fill.
        let exts: Vec<&str> =
            exts.iter().chain(lantern_fig_format::raw::openable_extensions()).chain(&lantern_fig_format::video::EXTENSIONS).copied().collect();
        let title = if place { i18n::tr("Place image") } else { i18n::tr("Import") };
        self.pick_file(title, &exts, true, |app, file| {
            #[cfg(not(target_arch = "wasm32"))]
            crate::pending_open::queue_file(app, "file.import", file);
            #[cfg(target_arch = "wasm32")]
            app.run_user("file.import", file);
        });
    }

    /// Pick a file to open or import; `done` gets it as `file.open` and `file.import` take it (a
    /// path, or the name and contents where the platform has no paths). `pin`: as
    /// [`FigApp::pick_open`]'s file in front.
    pub(crate) fn pick_file(&mut self, title: &str, exts: &[&str], pin: bool, done: impl FnOnce(&mut FigApp, Value) + 'static) {
        self.start_pick(
            |services| -> PickFuture {
                match services.pick_open_contents(title, exts) {
                    Some(read) => {
                        Box::pin(async move { read.await.map(|r| r.map_or_else(Picked::Unreadable, |(name, bytes)| Picked::Contents(name, bytes))) })
                    }
                    None => {
                        let pick = services.pick_open(title, exts);
                        Box::pin(async move { pick.await.map(Picked::Path) })
                    }
                }
            },
            pin,
            move |app, picked| match picked.file_params() {
                Ok(file) => done(app, file),
                Err(why) => app.show_error(why),
            },
        );
    }

    /// Pick a file to open. `done` runs with the file in front now back in front (and not at all
    /// if that file closed meanwhile).
    pub fn pick_open(&mut self, title: &str, exts: &[&str], done: impl FnOnce(&mut FigApp, PathBuf) + 'static) {
        self.start_dialog(|services| services.pick_open(title, exts), true, done);
    }

    /// Pick where to save; `done` runs as [`FigApp::pick_open`]'s does.
    pub fn pick_save(&mut self, title: &str, name: &str, exts: &[&str], done: impl FnOnce(&mut FigApp, PathBuf) + 'static) {
        self.start_dialog(|services| services.pick_save(title, name, exts), true, done);
    }

    /// Hand a command result's base64 `data` over as a download named `name`, where the platform
    /// saves by downloads rather than save dialogs (the browser, #969). Says so when nothing arrived.
    pub(crate) fn download(&mut self, name: &str, result: &Value) -> bool {
        use base64::Engine as _;
        let bytes = result["data"].as_str().and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok());
        if bytes.is_some_and(|b| self.services.download(name, &b)) {
            return true;
        }
        self.toast(i18n::trf("Couldn't download {name}", &[("name", &name)]));
        false
    }

    /// Pick a folder; `done` runs as [`FigApp::pick_open`]'s does.
    pub fn pick_folder(&mut self, title: &str, done: impl FnOnce(&mut FigApp, PathBuf) + 'static) {
        self.start_dialog(|services| services.pick_folder(title), true, done);
    }

    /// Open a native dialog from the window drawing now, for the file in front (`pin`).
    fn start_dialog(&mut self, start: impl FnOnce(&mut dyn Services) -> DialogFuture, pin: bool, done: impl FnOnce(&mut FigApp, PathBuf) + 'static) {
        self.start_pick(
            |services| -> PickFuture {
                let pick = start(services);
                Box::pin(async move { pick.await.map(Picked::Path) })
            },
            pin,
            move |app, picked| {
                if let Picked::Path(p) = picked {
                    done(app, p);
                }
            },
        );
    }

    /// [`FigApp::start_dialog`] for any kind of pick.
    pub(crate) fn start_pick(
        &mut self,
        start: impl FnOnce(&mut dyn Services) -> PickFuture,
        pin: bool,
        done: impl FnOnce(&mut FigApp, Picked) + 'static,
    ) {
        if self.pending_dialog.is_some() {
            return;
        }
        let doc = if pin { self.session.ds().ok().filter(|d| self.shows(d.uid)).map(|d| d.uid) } else { None };
        let future = start(self.services.as_mut());
        self.pending_dialog = Some(PendingDialog { future, picked: None, done: Box::new(done), doc, window: self.windows.current });
        if let Some(ctx) = &self.ui_context {
            ctx.request_repaint();
        }
    }

    /// Once the dialog has a path, its continuation runs in the window that holds its file, with
    /// that file in front; then the tab in front before comes back (unless the dialog opened a file).
    pub(crate) fn poll_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.pending_dialog else { return };
        if d.picked.is_none() {
            let waker = Waker::from(Arc::new(RepaintWaker(ctx.clone())));
            let Poll::Ready(picked) = d.future.as_mut().poll(&mut TaskContext::from_waker(&waker)) else { return };
            d.picked = picked;
        }
        let (doc, origin, picked) = (d.doc, d.window, d.picked.is_some());
        let index = doc.map(|u| self.session.docs.iter().position(|ds| ds.uid == u));
        // Cancelled, or its file closed meanwhile.
        if !picked || index == Some(None) {
            self.pending_dialog = None;
            return;
        }
        let window = match doc {
            Some(u) => self.windows.of(u),
            None if self.windows.exists(origin) => origin,
            None => 0,
        };
        if window != self.windows.current {
            ctx.request_repaint_of(windows::viewport(window));
            return;
        }
        let Some(PendingDialog { picked: Some(picked), done, .. }) = self.pending_dialog.take() else { return };
        let before = self.session.ds().ok().map(|d| d.uid);
        if let Some(Some(i)) = index {
            self.session.active = i;
        }
        done(self, picked);
        if doc.is_some()
            && self.session.ds().ok().map(|d| d.uid) == doc
            && let Some(i) = before.and_then(|u| self.session.docs.iter().position(|d| d.uid == u))
        {
            self.session.active = i;
        }
    }

    /// Every [`AUTOSAVE_SECS`], each open document with unsaved changes since its last version
    /// gets an autosave checkpoint in its version history.
    pub(super) fn autosave_tick(&mut self, ctx: &egui::Context, now: f64) {
        if now < self.ui.next_autosave {
            // Wake up for it even if nothing else draws a frame by then.
            repaint_in(ctx, self.ui.next_autosave - now);
            return;
        }
        if self.ui.next_autosave > 0.0 {
            let active = self.session.active;
            for i in 0..self.session.docs.len() {
                self.session.active = i;
                let _ = self.session.execute("version.autosave", &json!({}));
            }
            self.session.active = active;
        }
        self.ui.next_autosave = now + AUTOSAVE_SECS;
        repaint_in(ctx, AUTOSAVE_SECS);
    }

    /// With auto-save on, debounce edits and save due revisions serially through the Save worker.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn auto_save_tick(&mut self, ctx: &egui::Context, now: f64) {
        if !self.session.prefs.auto_save {
            self.ui.auto_save_at = None;
            self.async_control.auto_batch.clear();
            self.async_control.auto_error = false;
            return;
        }
        let due = |d: &&lantern_fig_engine::DocState| {
            d.path.as_deref().is_some_and(|p| d.images_lost_saving_to(p).is_none())
                && !d.has_repaired_file()
                && d.branch_of.is_none()
                && d.preview.is_none()
                && d.is_dirty()
        };
        if self.async_control.has_in_flight() {
            return;
        }
        if self.async_control.auto_batch.is_empty() {
            let changes: Vec<_> = self.session.docs.iter().filter(due).map(|d| (d.uid, d.revision)).collect();
            if changes.is_empty() {
                self.ui.auto_save_at = None;
                return;
            }
            let retry = std::mem::take(&mut self.async_control.auto_error);
            let at = match &self.ui.auto_save_at {
                Some((at, was)) if *was == changes && !retry => *at,
                _ => now + if retry { AUTO_SAVE_RETRY_SECS } else { AUTO_SAVE_SECS },
            };
            if now < at {
                self.ui.auto_save_at = Some((at, changes));
                repaint_in(ctx, at - now);
                return;
            }
            self.ui.auto_save_at = None;
            self.async_control.auto_batch.extend(changes);
        }
        if self.session.docs.iter().any(|d| d.interaction.is_some() || d.text_preview.is_some()) {
            repaint_in(ctx, 1.0);
            return;
        }
        while let Some((uid, revision)) = self.async_control.auto_batch.pop_front() {
            if !self.session.docs.iter().filter(due).any(|d| d.uid == uid && d.revision == revision) {
                continue;
            }
            match crate::control_async::spawn_auto_save(self, uid) {
                Ok(()) if self.async_control.has_in_flight() => {
                    repaint_in(ctx, 0.05);
                    return;
                }
                Ok(()) => {}
                Err(error) => {
                    self.async_control.auto_error = true;
                    self.toast(i18n::trf("Couldn't save automatically: {error}", &[("error", &error)]));
                }
            }
        }
        // A tab changed or a save failed after the batch was queued. Schedule its next attempt
        // on the next tick, with the new revisions and the appropriate delay.
        ctx.request_repaint();
    }
}

/// A native document file name: the document format a Save writes (a `.fig` is an export copy).
fn is_document_file(name: &str) -> bool {
    Path::new(name).extension().and_then(OsStr::to_str).is_some_and(lantern_fig_format::is_native_extension)
}
