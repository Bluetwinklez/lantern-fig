//! Opening this start's files behind the home screen.
//!
//! The window shows its home screen first. Once a frame drew, a worker reads and decodes the files
//! named on the command line, the recovery copies and the last session's tabs
//! ([`ReadAhead`]); then, on the UI thread, they open in the order they always did ([`Opening::finish`]),
//! without reading a file there. Until then control requests wait, the saved session is left
//! alone ([`FigApp::starting`]), and closing the window keeps everything for the next start.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use lantern_fig_engine::Session;
use lantern_fig_engine::cmd::file::ReadAhead;
use lantern_fig_ui_egui::FigApp;
use serde_json::json;

use crate::{recovery, services};

/// What a start opens.
pub struct Opening {
    /// The files named on the command line.
    pub files: Vec<String>,
    /// The invite link named there.
    pub join: Option<String>,
    /// Where recovery copies are kept.
    pub recovery_root: Option<PathBuf>,
    /// Whether the last run's windows and tabs come back.
    pub start: services::Start,
    /// Preferences kept before windows were have only the open files: those open again.
    pub reopen: bool,
    /// With nothing open in the end, start in a new file.
    pub new_file: bool,
}

/// Every path in `files`, `session`'s saved tabs or its open files that this start opens.
fn documents(opening: &Opening, session: &Session) -> Vec<String> {
    let mut paths = opening.files.clone();
    if opening.reopen {
        paths.extend(session.prefs.open_files.iter().cloned());
    }
    if opening.start == services::Start::Restore {
        paths.extend(session.prefs.session.windows.iter().flat_map(|w| w.tabs.iter().filter_map(|tab| tab.path.clone())));
    }
    paths
}

/// Read what a start opens (on a worker).
fn read(documents: &[String], recovery_root: Option<&std::path::Path>) -> ReadAhead {
    let mut ahead = ReadAhead::default();
    for path in documents {
        ahead.read_document(path);
    }
    if let Some(root) = recovery_root {
        recovery::read_ahead(root, &mut ahead);
    }
    ahead
}

impl Opening {
    /// Open everything on the UI thread, with what `ahead` read already.
    pub fn finish(self, fig: &mut FigApp, copies: &recovery::Shared, ahead: ReadAhead) {
        // Files named on the command line and the app's own folders are not confined.
        let roots = fig.automation_roots.take();
        fig.session.read_ahead = ahead;
        // Files opened by hand on the home screen meanwhile keep their place in front.
        let by_hand = !fig.session.docs.is_empty();
        crate::open_startup_files(fig, &self.files);
        let session = &mut fig.session;
        let mut opened: Vec<u64> = session.docs.iter().map(|d| d.uid).collect();
        // Documents a crashed or killed run left unsaved come back; this run keeps its own copies.
        let recovered = self.recovery_root.as_deref().map(|r| recovery::recover_all(r, session)).unwrap_or_default();
        let mut own = self.recovery_root.as_deref().and_then(recovery::Recovery::start);
        let recovery_unavailable = self.recovery_root.is_some() && own.is_none();
        // Copies of online files stay until their files arrive from their servers.
        if let Some(r) = own.as_mut() {
            r.adopt(recovered.waiting);
        }
        *recovery::lock(copies) = own;
        let mut failed_open = None;
        let before: Vec<u64> = session.docs.iter().map(|d| d.uid).collect();
        if self.start == services::Start::Restore {
            services::restore_session(session);
        } else if self.reopen {
            for (path, e) in session.reopen_files() {
                log::error!("{path}: {e}");
                let name = std::path::Path::new(&path).file_name().map_or_else(|| path.clone(), |n| n.to_string_lossy().into_owned());
                failed_open = Some(format!("{name}: {e}"));
            }
        }
        // A file named on the command line stays in front.
        if let Some(i) = opened.last().and_then(|uid| session.docs.iter().position(|d| d.uid == *uid)) {
            session.active = i;
        }
        opened.extend(session.docs.iter().map(|d| d.uid).filter(|u| !before.contains(u)));
        // The home screen offers the last session after a run that didn't get through restoring it;
        // a restored online file on its way from its server is this run's file.
        let offered = self.start == services::Start::Guarded;
        if session.docs.is_empty() && self.new_file && !offered && session.restore.joining().next().is_none() {
            let _ = session.execute("file.new", &json!({}));
        }
        // Whatever wasn't opened after all isn't kept.
        session.read_ahead = ReadAhead::default();
        fig.automation_roots = roots;
        if !by_hand {
            fig.ui.home = offered;
        }
        // Files named on the command line or reopened are the user's too: their missing fonts are
        // listed.
        fig.ui.font_checks.extend(opened);
        fig.note_recovered(recovered.copies);
        if let Some(message) = failed_open {
            fig.show_error(message);
        }
        if !recovered.warnings.is_empty() {
            fig.toast(recovered.warnings.join("\n"));
        }
        if recovery_unavailable {
            fig.warn_recovery_write();
        }
        if let Some(link) = &self.join {
            lantern_fig_ui_egui::live::open_invite(fig, link);
        }
        fig.starting = None;
    }
}

/// An [`Opening`] on its way.
pub struct Startup {
    opening: Option<Opening>,
    reading: Option<Receiver<ReadAhead>>,
}

impl Startup {
    /// `fig` shows its home screen until this start's files are open.
    pub fn new(fig: &mut FigApp, opening: Opening) -> Self {
        fig.starting = Some(fig.now_secs());
        Self { opening: Some(opening), reading: None }
    }

    /// This start's files aren't open yet.
    pub fn pending(&self) -> bool {
        self.opening.is_some()
    }

    /// The files aren't even being read yet.
    pub fn waiting(&self) -> bool {
        self.opening.is_some() && self.reading.is_none()
    }

    /// A window that draws no frames (it opened minimized) opens its files all the same.
    pub fn tick(&mut self, fig: &FigApp, ctx: &egui::Context) {
        let Some(since) = fig.starting.filter(|_| self.waiting()) else { return };
        let left = WITHOUT_FRAMES - (fig.now_secs() - since);
        if left <= 0.0 {
            self.begin(fig, ctx);
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        }
    }

    /// The home screen was drawn: read the files. A crash while they open makes the next start
    /// offer them instead (the restoring mark).
    pub fn begin(&mut self, fig: &FigApp, ctx: &egui::Context) {
        let Some(opening) = self.opening.as_ref().filter(|_| self.reading.is_none()) else { return };
        if opening.start == services::Start::Restore
            && let Some(dir) = services::config_dir()
        {
            services::mark_restoring(&dir, true);
        }
        let (documents, root) = (documents(opening, &fig.session), opening.recovery_root.clone());
        let (tx, rx) = channel();
        let repaint = ctx.clone();
        // Without a worker (or with one that failed) the files are read as they open.
        let job = move || {
            let ahead = std::panic::catch_unwind(|| read(&documents, root.as_deref())).unwrap_or_default();
            let _ = tx.send(ahead);
            repaint.request_repaint_of(egui::ViewportId::ROOT);
        };
        if let Err(e) = std::thread::Builder::new().name("lantern-fig-startup".into()).stack_size(READ_STACK).spawn(job) {
            log::warn!("startup worker: {e}");
            ctx.request_repaint();
        }
        self.reading = Some(rx);
    }

    /// Open the files once they are read. Whether they opened now.
    pub fn poll(&mut self, fig: &mut FigApp, copies: &recovery::Shared) -> bool {
        let Some(rx) = &self.reading else { return false };
        let ahead = match rx.try_recv() {
            Ok(ahead) => ahead,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => ReadAhead::default(),
        };
        self.reading = None;
        let Some(opening) = self.opening.take() else { return false };
        opening.finish(fig, copies, ahead);
        true
    }
}

/// Seconds a start waits for the home screen to be drawn before it reads its files anyway.
const WITHOUT_FRAMES: f64 = 2.0;

/// Deep documents need as much stack here as on the threads that render them.
const READ_STACK: usize = 8 << 20;
