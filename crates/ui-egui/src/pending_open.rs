// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Files waiting to open or import. A card remains visible while their data is being read.

use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Waker};

use lantern_fig_doc::NodeId;
use serde_json::{Value, json};

use crate::i18n::{tr, trf, trn};
use crate::theme::{Tokens, semibold};
use crate::{FigApp, ReadFuture, RepaintWaker};

/// A dropped file waiting to be opened (`file.open`, a document of its own) or imported
/// (`file.import`, into the current document).
pub struct PendingOpen {
    /// What the card shows for it (the file name).
    pub label: String,
    pub params: Value,
    pub command: &'static str,
    /// Canvas imports stay with the document and page that received the drop.
    pub target: Option<ImportTarget>,
    /// The file's contents still on their way; they go into `params` as `data` once read.
    pub read: Option<ReadFuture>,
    #[cfg(not(target_arch = "wasm32"))]
    pub roots: Option<Arc<lantern_fig_engine::file_access::Roots>>,
}

pub struct ImportTarget {
    pub uid: u64,
    pub page: NodeId,
    pub name: String,
}

/// Queue a file picked by a dialog, retaining the document and page for imports.
pub fn queue_file(app: &mut FigApp, command: &'static str, params: Value) {
    let source = params.get("path").or_else(|| params.get("name")).and_then(Value::as_str).unwrap_or_default();
    let label = std::path::Path::new(source).file_name().and_then(|name| name.to_str()).unwrap_or(source).to_owned();
    let target = if command == "file.import" {
        app.session.ds().ok().map(|d| ImportTarget { uid: d.uid, page: d.page, name: d.doc.name.clone() })
    } else {
        None
    };
    if pending_count(app) == 0 {
        app.ui.pending_open_frames = 0;
    }
    app.ui.pending_opens.push(PendingOpen {
        label,
        params,
        command,
        target,
        read: None,
        #[cfg(not(target_arch = "wasm32"))]
        roots: lantern_fig_engine::file_access::current().or_else(|| app.automation_roots.clone()),
    });
    if let Some(ctx) = &app.ui_context {
        ctx.request_repaint_of(crate::windows::viewport(app.windows.current));
    }
}

#[cfg(not(target_arch = "wasm32"))]
enum PreparedFile {
    Open(lantern_fig_engine::cmd::file::PreparedOpen),
    Import(lantern_fig_engine::cmd::file::ImportedEdit),
}

#[cfg(not(target_arch = "wasm32"))]
type FileReply = (Value, lantern_fig_engine::Result<PreparedFile>);

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct FileJob {
    result: std::sync::mpsc::Receiver<FileReply>,
    pending: PendingOpen,
    /// Import placement belongs to this exact document snapshot.
    target: Option<(u64, lantern_fig_engine::cmd::file::ImportDestination)>,
    roots: Option<Arc<lantern_fig_engine::file_access::Roots>>,
}

#[cfg(not(target_arch = "wasm32"))]
fn start_file(app: &mut FigApp, ctx: &egui::Context) {
    let mut pending = app.ui.pending_opens.remove(0);
    let command = pending.command;
    let params = std::mem::take(&mut pending.params);
    let target = pending.target.as_ref().and_then(|target| {
        app.session.docs.iter().find(|d| d.uid == target.uid)
            .map(|d| (d.uid, lantern_fig_engine::cmd::file::ImportDestination::new(d, target.page)))
    });
    let destination = target.as_ref().map(|(_, target)| target.clone());
    let roots = pending.roots.clone().or_else(|| app.automation_roots.clone());
    let job = crate::control_async::spawn_file_job("lantern-fig-open", ctx, roots.clone(), move || {
        use lantern_fig_engine::cmd::file::PreparedOpen;
        let result = lantern_fig_engine::guard::run(command, || {
            if matches!(command, "file.open" | "file.openRecent") {
                PreparedOpen::read(&params).map(PreparedFile::Open)
            } else {
                destination.ok_or(lantern_fig_engine::EngineError::NoDocument)?.prepare(&params).map(PreparedFile::Import)
            }
        });
        (params, result)
    });
    match job {
        Ok(result) => app.ui.pending_file_job = Some(FileJob { result, pending, target, roots }),
        Err(error) => {
            app.show_error(error.to_string());
            ctx.request_repaint();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn finish_file(app: &mut FigApp, job: FileJob, (params, result): FileReply) {
    let command = job.pending.command;
    let uid = job.pending.target.as_ref().map(|t| t.uid);
    let canvas = params.get("x").is_some();
    let stale = job.target.as_ref().is_some_and(|(uid, target)| {
        app.session.docs.iter().find(|d| d.uid == *uid).is_some_and(|doc| !target.current(doc))
    });
    let pending = PendingOpen { params, ..job.pending };
    let result = lantern_fig_engine::file_access::confined(job.roots.as_ref(), || {
        run_pending_with(app, pending, |app, command, params| {
            if stale {
                cancel(app, tr("The destination document changed. Nothing was imported.").to_string());
                return None;
            }
            if result.is_err() && command == "file.openRecent"
                && params["path"].as_str().is_some_and(|path| !lantern_fig_engine::file_access::exists(path))
            {
                return app.run_user(command, params);
            }
            let result = result.and_then(|prepared| match prepared {
                PreparedFile::Open(opened) => opened.apply(&mut app.session, command, &params),
                PreparedFile::Import(import) => import.apply(&mut app.session, &params),
            });
            app.handle_ui_requests();
            app.observe_presentation();
            app.finish_user_file_command(command, params, result)
        })
    });
    note_result(app, command, canvas, uid, result.as_ref());
}

/// Queues dropped file `f` to open as a document of its own: by path, or by its contents when there
/// is no file on disk to read. Callers checked its extension, so there is a name to tell the format by.
pub(crate) fn open_dropped(app: &mut FigApp, f: &egui::DroppedFileHandle) {
    let path = f.path();
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let (params, read) =
        if path.exists() { (json!({"path": path.to_string_lossy()}), None) } else { (json!({"name": name}), Some(crate::dropped_bytes(f, &name))) };
    app.ui.pending_opens.push(PendingOpen {
        label: name,
        params,
        command: "file.open",
        target: None,
        read,
        #[cfg(not(target_arch = "wasm32"))]
        roots: lantern_fig_engine::file_access::current(),
    });
}

fn run_pending(app: &mut FigApp, pending: PendingOpen) -> Option<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let roots = pending.roots.clone().or_else(|| app.automation_roots.clone());
        lantern_fig_engine::file_access::confined(roots.as_ref(), || run_pending_with(app, pending, FigApp::run_user))
    }
    #[cfg(target_arch = "wasm32")]
    run_pending_with(app, pending, FigApp::run_user)
}

/// Run `command` with `run` in the document and on the page of `target`, whichever tab is in front.
pub(crate) fn run_in_target(
    app: &mut FigApp, target: ImportTarget, command: &'static str, params: Value,
    run: impl FnOnce(&mut FigApp, &str, Value) -> Option<Value>,
) -> Option<Value> {
    let pending = PendingOpen {
        label: String::new(),
        params,
        command,
        target: Some(target),
        read: None,
        #[cfg(not(target_arch = "wasm32"))]
        roots: None,
    };
    run_pending_with(app, pending, run)
}

fn run_pending_with(
    app: &mut FigApp, pending: PendingOpen, run: impl FnOnce(&mut FigApp, &str, Value) -> Option<Value>,
) -> Option<Value> {
    let target = match pending.target {
        Some(target) => target,
        None if pending.command != "file.import" => return run(app, pending.command, pending.params),
        None => {
            cancel(app, tr("The destination document is unavailable. Nothing was imported.").to_string());
            return None;
        }
    };
    let Some(index) = app.session.docs.iter().position(|doc| doc.uid == target.uid) else {
        cancel(app, tr("The destination document was closed. Nothing was imported.").to_string());
        return None;
    };
    if !app.session.docs[index].doc.pages.contains(&target.page) {
        cancel(app, tr("The destination page was removed. Nothing was imported.").to_string());
        return None;
    }

    let previous = app.session.ds().ok().map(|doc| doc.uid);
    let previous_page = app.session.docs[index].page;
    let previous_selection = app.session.docs[index].selection.clone();
    app.session.active = index;
    app.session.docs[index].page = target.page;
    let result = run(app, pending.command, pending.params);
    if previous_page != target.page
        && let Some(doc) = app.session.docs.iter_mut().find(|doc| doc.uid == target.uid)
        && doc.doc.pages.contains(&previous_page)
    {
        doc.page = previous_page;
        doc.selection = previous_selection;
        doc.clean_selection();
    }
    if let Some(index) = previous.and_then(|uid| app.session.docs.iter().position(|doc| doc.uid == uid)) {
        app.session.active = index;
    }
    result
}

/// An import that has no destination left: nothing is imported, and the user is told why.
fn cancel(app: &mut FigApp, message: String) {
    app.show_error(message);
}

/// Space between files dropped together on the canvas.
const IMPORT_GAP: f64 = 20.0;

/// Frames the card is drawn before the files open: egui lays a new card out invisibly on its first
/// frame, so the second one is the first the window shows.
const FRAMES_BEFORE_OPENING: u8 = 2;

/// Polls the contents still being read: those that arrived go into their file's parameters, files
/// that couldn't be read are dropped with a message. Whether any are still on their way.
fn read_contents(app: &mut FigApp, ctx: &egui::Context) -> bool {
    let waker = Waker::from(Arc::new(RepaintWaker(ctx.clone())));
    let mut cx = TaskContext::from_waker(&waker);
    let mut reading = false;
    let mut unread = Vec::new();
    app.ui.pending_opens.retain_mut(|pending| {
        let Some(read) = pending.read.as_mut() else { return true };
        match read.as_mut().poll(&mut cx) {
            Poll::Pending => {
                reading = true;
                true
            }
            Poll::Ready(Ok(bytes)) => {
                use base64::Engine as _;
                pending.params["data"] = json!(base64::engine::general_purpose::STANDARD.encode(&bytes));
                pending.read = None;
                true
            }
            Poll::Ready(Err(why)) => {
                unread.push(why);
                false
            }
        }
    });
    for why in unread {
        app.show_error(why);
    }
    reading
}

pub(crate) fn pending_count(app: &FigApp) -> usize {
    let queued = app.ui.pending_opens.len();
    #[cfg(not(target_arch = "wasm32"))]
    let queued = queued + app.ui.pending_file_job.is_some() as usize;
    queued
}

/// The card while files wait, then (once it has been on screen and their contents are read) open
/// them. Called before the import report, so a report for these files shows after them.
pub fn pending_opens(app: &mut FigApp, ctx: &egui::Context) {
    if !app.ui.fig_import_retries.is_empty() {
        return;
    }
    let reading = read_contents(app, ctx);
    if pending_count(app) == 0 {
        app.ui.pending_open_frames = 0;
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let mut working = false;
    #[cfg(target_arch = "wasm32")]
    let working = false;
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::mpsc::TryRecvError;
        if let Some(job) = app.ui.pending_file_job.take() {
            match job.result.try_recv() {
                Ok(reply) => {
                    finish_file(app, job, reply);
                    if app.ui.fig_import_retries.is_empty() {
                        draw_pending(app, ctx);
                    }
                    ctx.request_repaint();
                    return;
                }
                Err(TryRecvError::Empty) => {
                    app.ui.pending_file_job = Some(job);
                    working = true;
                }
                Err(TryRecvError::Disconnected) => {
                    app.show_error(format!("{}: file worker stopped", job.pending.label));
                    ctx.request_repaint();
                    return;
                }
            }
        }
    }
    if !working && !reading && app.ui.pending_open_frames >= FRAMES_BEFORE_OPENING {
        while !app.ui.pending_opens.is_empty() && app.ui.fig_import_retries.is_empty() {
            #[cfg(not(target_arch = "wasm32"))]
            if needs_worker(app) {
                start_file(app, ctx);
                return draw_pending(app, ctx);
            }
            let pending = app.ui.pending_opens.remove(0);
            let command = pending.command;
            let canvas = pending.params.get("x").is_some();
            let uid = pending.target.as_ref().map(|t| t.uid);
            let result = run_pending(app, pending);
            note_result(app, command, canvas, uid, result.as_ref());
        }
        ctx.request_repaint();
        return;
    }
    if app.ui.pending_open_frames < FRAMES_BEFORE_OPENING {
        app.ui.pending_open_frames += 1;
        ctx.request_repaint();
    }
    draw_pending(app, ctx);
}

#[cfg(not(target_arch = "wasm32"))]
fn needs_worker(app: &FigApp) -> bool {
    let pending = &app.ui.pending_opens[0];
    match pending.command {
        "file.open" | "file.openRecent" => {
            !pending.params["reload"].as_bool().unwrap_or(false)
                && !pending.params["path"].as_str().is_some_and(|path| {
                    app.session.docs.iter().filter_map(|d| d.path.as_deref()).any(|p| lantern_fig_engine::file_access::same_file(p, path))
                })
        }
        "file.import" => pending.target.as_ref().is_some_and(|target| {
            app.session.docs.iter().any(|d| d.uid == target.uid && d.doc.pages.contains(&target.page))
        }),
        _ => false,
    }
}

fn note_result(app: &mut FigApp, command: &str, canvas: bool, uid: Option<u64>, result: Option<&Value>) {
    if result.is_some_and(|r| r.get("index").is_some()) && matches!(command, "file.open" | "file.openRecent") {
        app.ui.home = false;
    }
    // Files dropped together land side by side: each starts where the previous one ends.
    if app.ui.pending_opens.is_empty() {
        app.ui.pending_open_frames = 0;
    }
    if canvas && command == "file.import"
        && let Some(id) = result.and_then(|r| r.get("id")?.as_u64())
        && let Some(doc) = app.session.docs.iter().find(|d| Some(d.uid) == uid)
        && let Some(bounds) = doc.doc.world_bounds(NodeId(id))
        && let Some(next) = app.ui.pending_opens.iter_mut().find(|p| p.command == "file.import" && p.params.get("x").is_some())
    {
        next.params["x"] = json!(bounds.x1 + IMPORT_GAP);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn wait_for_pending(app: &mut FigApp, ctx: &egui::Context, mut frame: impl FnMut(&mut FigApp, &egui::Context)) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while pending_count(app) != 0 {
        assert!(std::time::Instant::now() < deadline, "pending file operations finished");
        frame(app, ctx);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// Seconds this start's files may take before the card says they are on their way.
const STARTING_CARD_AFTER: f64 = 0.5;

/// The card over the home screen while this start's files are still being read.
pub(crate) fn starting(app: &FigApp, ctx: &egui::Context) {
    let Some(since) = app.starting else { return };
    let waited = app.now_secs() - since;
    if waited < STARTING_CARD_AFTER {
        crate::repaint_in(ctx, STARTING_CARD_AFTER - waited);
        return;
    }
    crate::dialogs::window("", ctx).id(egui::Id::unique("starting")).title_bar(false).movable(false).interactable(false).fade_in(false).show(
        ctx,
        |ui| {
            ui.set_width(480.0);
            ui.label(egui::RichText::new(tr("Opening the file…")).font(semibold(13.0)));
        },
    );
}

fn draw_pending(app: &FigApp, ctx: &egui::Context) {
    #[cfg(not(target_arch = "wasm32"))]
    let running = app.ui.pending_file_job.as_ref().map(|job| &job.pending);
    #[cfg(target_arch = "wasm32")]
    let running: Option<&PendingOpen> = None;
    let pending = running.into_iter().chain(app.ui.pending_opens.iter());
    let Some(first) = pending.clone().next() else { return };
    let title = match first.command {
        "file.import" | "image.replace" => {
            let name = first.target.as_ref().map(|target| target.name.clone())
                .or_else(|| app.session.doc().ok().map(|d| d.name.clone()))
                .unwrap_or_default();
            trf("Adding to {name}", &[("name", &name)])
        }
        _ => trn("Opening {n} files as new files", pending_count(app), &[]),
    };
    let t = Tokens::get(ctx);
    crate::dialogs::window("", ctx).id(egui::Id::unique("pending_open")).title_bar(false).movable(false).interactable(false).fade_in(false).show(
        ctx,
        |ui| {
            ui.set_width(480.0);
            ui.label(egui::RichText::new(title).font(semibold(13.0)));
            ui.add_space(12.0);
            for p in pending {
                ui.horizontal(|ui| {
                    ui.label(p.label.as_str());
                });
            }
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(tr("Opening the file…")).color(t.text_secondary));
            });
        },
    );
}
