// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Off-UI-thread workers for slow control-channel and save operations (`file.save` and `ui.render`).
//!
//! Snapshotting `Arc<Document>` / `PreparedNativeSave` on the UI thread takes microseconds; moving
//! PNG rasterization, base64 encoding, thumbnail rendering, and ZIP compression onto dedicated
//! worker threads keeps the desktop event loop responsive while agents render or save large files.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};

use base64::Engine as _;
use egui::Context;
use lantern_fig_doc::{ExportFormat, ExportSize, NodeId};
use lantern_fig_engine::EngineError;
use lantern_fig_engine::cmd::file::{Next, BatchExport, CompletedNativeSave, PreparedExport, PreparedNativeSave, export_bytes, export_ids};
use lantern_fig_engine::file_access::Roots;
use serde_json::{Value, json};

use crate::FigApp;
use crate::control::{ControlReply, ControlRequest, RequestGate, in_document};

/// Start a desktop file job with the renderer's stack budget and the caller's file access roots.
pub(crate) fn spawn_file_job<T: Send + 'static>(
    name: &str,
    ctx: &Context,
    roots: Option<Arc<Roots>>,
    run: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<Receiver<T>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let repaint = ctx.clone();
    let viewport = ctx.viewport_id();
    std::thread::Builder::new().name(name.into()).stack_size(lantern_fig_render::RENDER_STACK).spawn(move || {
        // Wake the viewport even if a job panics and drops its sender.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lantern_fig_engine::file_access::confined(roots.as_ref(), run)));
        if let Ok(result) = result {
            let _ = tx.send(result);
        } else {
            drop(tx);
        }
        repaint.request_repaint_of(viewport);
    })?;
    Ok(rx)
}

enum DoneSave {
    Control { id: Value, reply: Sender<ControlReply>, result: Result<CompletedNativeSave, String> },
    Ui { result: lantern_fig_engine::Result<CompletedNativeSave>, save_as: bool, uid: Option<u64>, roots: Option<Arc<Roots>> },
    Auto(lantern_fig_engine::Result<CompletedNativeSave>),
}

struct QueuedSave {
    uid: u64,
    roots: Option<Arc<Roots>>,
    path: Option<String>,
}

/// A request whose slow part (reading and decoding a file, tracing an image, walking the font
/// folders) a worker is doing; the command then runs on the UI thread with the result.
struct Reading {
    request: ControlRequest,
    result: Receiver<Next>,
    /// The file in front when it was asked for: a command that acts on it still does.
    front: Option<u64>,
}

/// Completion channel for disk writes that need a UI-thread commit.
pub(crate) struct AsyncControl {
    tx: Sender<DoneSave>,
    rx: Receiver<DoneSave>,
    pub(crate) in_flight: usize,
    /// The tabs Save was chosen in while a save was being written: each is saved in turn once
    /// that one is committed, whichever tab is in front by then, under the file access roots the
    /// choice was made in (an agent's shortcut keeps its own).
    save_again: Vec<QueuedSave>,
    /// At most one request's file is read at a time, and requests behind it wait: they may be
    /// meant for what it opens.
    reading: Option<Reading>,
    /// The request whose worker is done: first in the queue, it runs next.
    ready: Option<RequestGate>,
    pub(crate) auto_error: bool,
    pub(crate) auto_batch: std::collections::VecDeque<(u64, u64)>,
}

impl Default for AsyncControl {
    fn default() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self { tx, rx, in_flight: 0, save_again: Vec::new(), reading: None, ready: None, auto_error: false, auto_batch: Default::default() }
    }
}

impl AsyncControl {
    pub(crate) fn has_in_flight(&self) -> bool {
        self.in_flight > 0
    }
}

/// Poll completed background saves on the UI thread, committing their saved state and delivering
/// control replies without blocking.
pub(crate) fn poll(app: &mut FigApp, ctx: &Context) {
    poll_reading(app, ctx);
    let completed: Vec<DoneSave> = app.async_control.rx.try_iter().collect();
    if completed.is_empty() {
        return;
    }
    completed.into_iter().for_each(|done| finish(app, done));
    ctx.request_repaint();
    crate::windows::repaint_others(app, ctx);
}

/// Test hook: wait for the saves in flight and commit them, as the frames that follow would.
#[cfg(test)]
pub(crate) fn finish_saves(app: &mut FigApp) {
    while app.async_control.has_in_flight() {
        let done = app.async_control.rx.recv().expect("a save in flight answers");
        finish(app, done);
    }
}

/// Commit one finished save on the UI thread and answer whoever asked for it.
fn finish(app: &mut FigApp, done: DoneSave) {
    app.async_control.in_flight = app.async_control.in_flight.saturating_sub(1);
    match done {
        DoneSave::Control { id, reply, result } => {
            let res = result.map(|saved| saved.commit(&mut app.session));
            let _ = reply.send(ControlReply { id, result: res });
        }
        DoneSave::Ui { result: Ok(saved), save_as, .. } => {
            let r = saved.commit(&mut app.session);
            if save_as {
                crate::dialogs::file_saved(app, &r);
            } else {
                app.toast_saved(&r);
            }
        }
        DoneSave::Ui { result: Err(err), uid, roots, .. } => show_save_error(app, err, uid, roots),
        DoneSave::Auto(Ok(saved)) => {
            let r = saved.commit_auto(&mut app.session);
            if r.get("warnings").is_some() {
                app.toast_saved(&r);
            }
        }
        DoneSave::Auto(Err(err)) => {
            app.async_control.auto_error = true;
            app.toast(crate::i18n::trf("Couldn't save automatically: {error}", &[("error", &err)]));
        }
    }
    while !app.async_control.has_in_flight() && !app.async_control.save_again.is_empty() {
        let QueuedSave { uid, roots, path } = app.async_control.save_again.remove(0);
        let Some(i) = app.session.docs.iter().position(|d| d.uid == uid) else { continue };
        let front = std::mem::replace(&mut app.session.active, i);
        lantern_fig_engine::file_access::confined(roots.as_ref(), || {
            if let Some(path) = path {
                app.save_to_picked_path(path);
            } else {
                app.save_in_background();
            }
        });
        if front < app.session.docs.len() {
            app.session.active = front;
        }
    }
}

/// The worker is done: its request goes to the front of the queue, to run with the result.
fn poll_reading(app: &mut FigApp, ctx: &Context) {
    let Some(Reading { mut request, result, front }) = app.async_control.reading.take() else { return };
    let next = match result.try_recv() {
        Ok(next) => Some(next),
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            app.async_control.reading = Some(Reading { request, result, front });
            return;
        }
        // Without a result the command does the work itself, and says what is wrong.
        Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
    };
    app.session.read_ahead.set_next(next);
    let opens = matches!(request.params.get("command").and_then(Value::as_str), Some("file.open" | "file.openRecent"));
    if !opens && app.session.ds().ok().map(|d| d.uid) != front && request.params.get("document").is_none_or(Value::is_null) {
        // Another tab came to the front meanwhile.
        request.params["document"] = json!(front);
    }
    app.async_control.ready = Some(request.state.clone());
    app.control_queue.insert(0, request);
    ctx.request_repaint();
}

/// Test hook: a worker is reading for a request.
#[cfg(test)]
pub(crate) fn reading(app: &FigApp) -> bool {
    app.async_control.reading.is_some()
}

/// Whether `r` waits: a file is being read for a request before it.
pub(crate) fn waits_for_read(app: &FigApp, r: &ControlRequest) -> bool {
    match &app.async_control.ready {
        Some(ready) => !ready.is(&r.state),
        None => app.async_control.reading.is_some(),
    }
}

/// Whether `r` is the request a worker read for. It is out of the queue then: the ones behind it
/// go on.
pub(crate) fn resumes(app: &mut FigApp, r: &ControlRequest) -> bool {
    let ours = app.async_control.ready.as_ref().is_some_and(|ready| ready.is(&r.state));
    if ours {
        app.async_control.ready = None;
    }
    ours
}

/// Start the slow part of `r` on a worker, when its command has one. `Some(r)`: it runs now.
fn read_first(app: &mut FigApp, ctx: &Context, r: ControlRequest) -> Option<ControlRequest> {
    if r.method != "engine.execute" {
        return Some(r);
    }
    let Some(command) = r.params.get("command").and_then(Value::as_str) else { return Some(r) };
    let params = r.params.get("params").cloned().unwrap_or_else(|| json!({}));
    let roots = r.roots.clone().or_else(|| app.automation_roots.clone());
    let work = lantern_fig_engine::file_access::confined(roots.as_ref(), || in_document(app, &r.params, |s| Ok(s.work_ahead(command, &params))));
    let Ok(Some(work)) = work else { return Some(r) };
    let front = app.session.ds().ok().map(|d| d.uid);
    match spawn_file_job("lantern-fig-mcp-read", ctx, roots, work) {
        Ok(result) => {
            app.async_control.reading = Some(Reading { request: r, result, front });
            None
        }
        // Without a worker the command reads for itself.
        Err(err) => {
            log::warn!("control read worker: {err}");
            Some(r)
        }
    }
}

fn is_save(r: &ControlRequest) -> bool {
    r.method == "engine.execute" && r.params.get("command").and_then(Value::as_str) == Some("file.save")
}

/// `file.saveAs` with a path: it writes a file like `file.save` does, so it waits its turn too
/// rather than cancelling the save in flight.
fn is_save_as_to_path(r: &ControlRequest) -> bool {
    r.method == "engine.execute"
        && r.params.get("command").and_then(Value::as_str) == Some("file.saveAs")
        && r.params.get("params").and_then(|p| p.get("path")).and_then(Value::as_str).is_some()
}

/// One save at a time: a `file.save` request waits while another save is being written, so the
/// two can't race each other to the file.
pub(crate) fn waits_for_save(app: &FigApp, r: &ControlRequest) -> bool {
    app.async_control.has_in_flight() && (is_save(r) || is_save_as_to_path(r))
}

/// Write `prepared` (a panic is an error, so the save in flight always ends).
fn write(prepared: PreparedNativeSave, roots: Option<&Arc<Roots>>) -> lantern_fig_engine::Result<CompletedNativeSave> {
    lantern_fig_engine::file_access::confined(roots, || lantern_fig_engine::guard::run("file.save", || prepared.write()))
}

fn show_save_error(app: &mut FigApp, err: EngineError, uid: Option<u64>, roots: Option<Arc<Roots>>) {
    if matches!(err, EngineError::SaveConflict(_)) && let Some(uid) = uid {
        app.offer_conflict_save_as(uid, roots);
    } else {
        app.show_error(err.to_string());
    }
}

/// Spawn a background native save for the UI Save action (`Cmd/Ctrl+S`). Returns `true` if handled
/// (either spawned or failed with an error toast), or `false` to fall back to synchronous save /
/// Save As dialog.
pub(crate) fn spawn_ui_save(app: &mut FigApp, path: Option<&str>, confirm_repair: bool) -> bool {
    if path.is_none() && !confirm_repair && app.ask_before_replacing_repaired_file() {
        return true;
    }
    let roots = lantern_fig_engine::file_access::current().or_else(|| app.automation_roots.clone());
    if app.async_control.has_in_flight() {
        if let Ok(uid) = app.session.ds().map(|d| d.uid) {
            let same = |save: &QueuedSave| {
                save.uid == uid && save.roots.as_ref().map(Arc::as_ptr) == roots.as_ref().map(Arc::as_ptr) && save.path.as_deref() == path
            };
            if !app.async_control.save_again.iter().any(same) {
                app.async_control.save_again.push(QueuedSave { uid, roots, path: path.map(str::to_owned) });
            }
        }
        return true;
    }
    let uid = app.session.docs.get(lantern_fig_engine::branches::file_tab(&app.session)).map(|d| d.uid);
    let prepared = lantern_fig_engine::file_access::confined(roots.as_ref(), || match path {
        Some(path) => PreparedNativeSave::prepare_as(&mut app.session, path, true),
        None => PreparedNativeSave::prepare(&mut app.session, &json!({"confirmRepair": confirm_repair})),
    });
    match prepared {
        Ok(Some(prepared)) => {
            let save_as = path.is_some();
            match spawn_save(app, prepared, roots.clone(), move |result| DoneSave::Ui { result, save_as, uid, roots }) {
                Ok(()) => app.toast(crate::i18n::tr("Saving…")),
                Err(err) => app.show_error(err.to_string()),
            }
            true
        }
        Ok(None) => false,
        Err(err) => {
            show_save_error(app, err, uid, roots);
            true
        }
    }
}

pub(crate) fn spawn_auto_save(app: &mut FigApp, uid: u64) -> Result<(), String> {
    let roots = app.automation_roots.clone();
    let prepared = lantern_fig_engine::file_access::confined(roots.as_ref(), || PreparedNativeSave::prepare_auto(&mut app.session, uid))
        .map_err(|err| err.to_string())?;
    if let Some(prepared) = prepared {
        spawn_save(app, prepared, roots, DoneSave::Auto).map_err(|err| err.to_string())?;
    }
    Ok(())
}

fn spawn_save(
    app: &mut FigApp,
    prepared: PreparedNativeSave,
    roots: Option<Arc<Roots>>,
    done: impl FnOnce(lantern_fig_engine::Result<CompletedNativeSave>) -> DoneSave + Send + 'static,
) -> std::io::Result<()> {
    let tx = app.async_control.tx.clone();
    let repaint = app.ui_context.clone();
    std::thread::Builder::new().name("lantern-fig-save".into()).stack_size(lantern_fig_render::RENDER_STACK).spawn(move || {
        let _ = tx.send(done(write(prepared, roots.as_ref())));
        if let Some(ctx) = repaint {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    })?;
    app.async_control.in_flight += 1;
    Ok(())
}

/// Intercept slow control requests (`ui.render` and native `engine.execute("file.save")`) and run
/// them off the UI thread. Returns `None` when the request was handled or spawned asynchronously,
/// or `Some(r)` to fall through to normal synchronous `control::handle`.
pub(crate) fn try_dispatch(app: &mut FigApp, ctx: &Context, r: ControlRequest) -> Option<ControlRequest> {
    if r.method == "ui.render" {
        dispatch_render(app, ctx, r);
        return None;
    }
    if is_save(&r) {
        return dispatch_save(app, ctx, r);
    }
    if let Some(command) = export_command(&r) {
        dispatch_export(app, ctx, r, command);
        return None;
    }
    read_first(app, ctx, r)
}

/// The slow export command a control request runs (`engine.execute` of `file.export` or
/// `file.exportLayers`), which run on a worker like a render.
fn export_command(r: &ControlRequest) -> Option<&'static str> {
    if r.method != "engine.execute" {
        return None;
    }
    match r.params.get("command").and_then(Value::as_str) {
        Some("file.export") => Some("file.export"),
        Some("file.exportLayers") => Some("file.exportLayers"),
        _ => None,
    }
}

/// What an export worker runs, with its inputs already taken from the session.
enum ExportWork {
    One(PreparedExport),
    Layers(BatchExport),
}

fn dispatch_export(app: &mut FigApp, ctx: &Context, r: ControlRequest, command: &'static str) {
    let params = r.params.get("params").cloned().unwrap_or_else(|| json!({}));
    // The transport abandons the request when its client times out: the export stops then.
    let abandoned = r.state.abandoned_flag();
    let work = in_document(app, &r.params, |s| {
        match command {
            "file.export" => PreparedExport::prepare(s, &params).map(|job| ExportWork::One(job.with_cancel(abandoned))),
            _ => BatchExport::prepare(s, &params).map(|job| ExportWork::Layers(job.with_cancel(abandoned))),
        }
        .map_err(|e| e.to_string())
    });
    let work = match work {
        Ok(work) => work,
        Err(err) => {
            let _ = r.reply.send(ControlReply { id: r.id, result: Err(err) });
            return;
        }
    };
    let roots = r.roots.or_else(|| app.automation_roots.clone());
    let id = r.id;
    let reply = r.reply;
    let id_bg = id.clone();
    let reply_bg = reply.clone();
    let repaint = ctx.clone();
    let spawned = std::thread::Builder::new().name("lantern-fig-mcp-export".into()).stack_size(lantern_fig_render::RENDER_STACK).spawn(move || {
        let result = lantern_fig_engine::file_access::confined(roots.as_ref(), || match work {
            ExportWork::One(one) => one.run(),
            ExportWork::Layers(batch) => lantern_fig_engine::guard::run("file.exportLayers", || batch.write(&params, |_, _| {})),
        })
        .map_err(|e| e.to_string());
        let _ = reply_bg.send(ControlReply { id: id_bg, result });
        repaint.request_repaint();
    });
    if let Err(err) = spawned {
        let _ = reply.send(ControlReply { id, result: Err(format!("couldn't start export worker: {err}")) });
    }
}

fn dispatch_render(app: &mut FigApp, ctx: &Context, r: ControlRequest) {
    let scale = r.params.get("scale").and_then(Value::as_f64).unwrap_or(1.0).clamp(0.01, ExportSize::MAX_SCALE);
    let path = r.params.get("path").and_then(Value::as_str).map(str::to_owned);
    // The layers `file.export` picks (the ids given, else the selection, else the page), as the
    // window's own `ui.render` asked it for them.
    let ids: Vec<NodeId> =
        r.params.get("ids").and_then(Value::as_array).map(|a| a.iter().filter_map(lantern_fig_engine::params::id_of).collect()).unwrap_or_default();
    let targets = if ids.is_empty() { json!({}) } else { json!({"ids": ids}) };
    let snapshot = in_document(app, &r.params, |s| {
        let ids = export_ids(s, &targets).map_err(|e| e.to_string())?;
        Ok((Arc::clone(&s.ds().map_err(|e| e.to_string())?.doc), ids))
    });

    let (doc, ids) = match snapshot {
        Ok(v) => v,
        Err(err) => {
            let _ = r.reply.send(ControlReply { id: r.id, result: Err(err) });
            return;
        }
    };

    let roots = r.roots.or_else(|| app.automation_roots.clone());
    let id = r.id;
    let reply = r.reply;
    let id_bg = id.clone();
    let reply_bg = reply.clone();
    let repaint = ctx.clone();
    let spawned = std::thread::Builder::new().name("lantern-fig-mcp-render".into()).stack_size(lantern_fig_render::RENDER_STACK).spawn(move || {
        let result = lantern_fig_engine::file_access::confined(roots.as_ref(), || {
            let bytes = export_bytes(&doc, &ids, ExportFormat::Png, scale).map_err(|e| e.to_string())?;
            match path {
                Some(path) => {
                    lantern_fig_engine::file_access::write(&path, &bytes).map_err(|e| e.to_string())?;
                    Ok(json!({"path": path, "bytes": bytes.len(), "format": "png"}))
                }
                None => Ok(json!({"format": "png", "data": base64::engine::general_purpose::STANDARD.encode(&bytes)})),
            }
        });
        let _ = reply_bg.send(ControlReply { id: id_bg, result });
        repaint.request_repaint();
    });
    if let Err(err) = spawned {
        let _ = reply.send(ControlReply { id, result: Err(format!("couldn't start render worker: {err}")) });
    }
}

fn dispatch_save(app: &mut FigApp, ctx: &Context, r: ControlRequest) -> Option<ControlRequest> {
    let params = r.params.get("params").cloned().unwrap_or_else(|| json!({}));
    let roots = r.roots.clone().or_else(|| app.automation_roots.clone());
    let prepared = lantern_fig_engine::file_access::confined(roots.as_ref(), || {
        in_document(app, &r.params, |s| PreparedNativeSave::prepare(s, &params).map_err(|e| e.to_string()))
    });
    match prepared {
        Ok(Some(prepared)) => {
            let tx = app.async_control.tx.clone();
            let id = r.id;
            let reply = r.reply;
            let id_bg = id.clone();
            let reply_bg = reply.clone();
            let repaint = ctx.clone();
            let spawned = std::thread::Builder::new().name("lantern-fig-mcp-save".into()).stack_size(lantern_fig_render::RENDER_STACK).spawn(move || {
                let result = write(prepared, roots.as_ref()).map_err(|e| e.to_string());
                let _ = tx.send(DoneSave::Control { id: id_bg, reply: reply_bg, result });
                repaint.request_repaint();
            });
            match spawned {
                Ok(_) => {
                    app.async_control.in_flight += 1;
                    None
                }
                Err(err) => {
                    let _ = reply.send(ControlReply { id, result: Err(format!("couldn't start save worker: {err}")) });
                    None
                }
            }
        }
        Ok(None) => Some(r),
        Err(err) => {
            let _ = r.reply.send(ControlReply { id: r.id, result: Err(err) });
            None
        }
    }
}
