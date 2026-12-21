//! A start shows its home screen first and reads its files behind it: nothing is parsed before
//! the first frame, the UI thread reads no file when they open, and a window closed before then
//! keeps the last session and the recovery copies for the next start.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lantern_fig_engine::Session;
use lantern_fig_engine::cmd::file::ReadAhead;
use lantern_fig_engine::restore::{SavedSession, SavedTab, SavedWindow};
use lantern_fig_ui_egui::{FigApp, NoServices};
use serde_json::json;

use crate::opening::{Opening, Startup};
use crate::recovery::{Recovery, Shared, wait_for_ended_runs};
use crate::services::{Start, shutdown};

fn root(name: &str) -> PathBuf {
    let r = std::env::temp_dir().join(format!("lantern-fig-opening-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&r);
    std::fs::create_dir_all(&r).unwrap();
    r
}

fn saved(dir: &Path, name: &str) -> String {
    let path = dir.join(format!("{name}.lfig")).to_string_lossy().into_owned();
    let mut s = Session::empty();
    s.execute("file.new", &json!({"name": name})).unwrap();
    s.execute("file.saveAs", &json!({"path": path})).unwrap();
    path
}

/// An app whose last run had `tabs` open.
fn app(tabs: &[String]) -> FigApp {
    let mut s = Session::empty();
    let tabs = tabs.iter().map(|path| SavedTab { path: Some(path.clone()), ..SavedTab::default() }).collect();
    s.prefs.session = SavedSession { windows: vec![SavedWindow { tabs, ..SavedWindow::default() }] };
    FigApp::new(s, Box::new(NoServices))
}

fn opening(files: Vec<String>, recovery_root: Option<PathBuf>, start: Start) -> Opening {
    Opening { files, join: None, recovery_root, start, reopen: false, new_file: false }
}

fn names(app: &FigApp) -> Vec<String> {
    app.session.docs.iter().map(|d| d.doc.name.clone()).collect()
}

fn frame(app: &mut FigApp, ctx: &egui::Context) {
    ctx.run_ui(egui::RawInput::default(), |ui| app.ui(ui)).textures_delta.clear();
}

#[test]
fn files_are_read_on_a_worker_after_the_home_screen_drew() {
    let dir = root("worker");
    let (tab, named) = (saved(&dir, "Tab"), saved(&dir, "Named"));
    let mut app = app(&[tab]);
    let copies: Shared = Arc::new(Mutex::new(None));
    let mut startup = Startup::new(&mut app, opening(vec![named], None, Start::Fresh));
    let ctx = egui::Context::default();
    frame(&mut app, &ctx);
    assert!(!startup.poll(&mut app, &copies) && app.session.docs.is_empty() && app.session.read_ahead.is_empty(), "nothing is read before the first frame");
    assert_eq!(app.session.prefs.session.tabs(), 1, "the empty window isn't kept over the last session");
    startup.begin(&app, &ctx);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !startup.poll(&mut app, &copies) {
        assert!(Instant::now() < deadline, "the files were read");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!startup.pending() && app.starting.is_none());
    assert_eq!(names(&app), ["Named"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn opening_uses_what_was_read_and_reads_nothing_again() {
    let dir = root("ahead");
    let (a, b, named) = (saved(&dir, "A"), saved(&dir, "B"), saved(&dir, "Named"));
    let recovery = dir.join("Recovery");
    let mut unsaved = Session::empty();
    unsaved.execute("file.new", &json!({"name": "Scratch"})).unwrap();
    unsaved.execute("shape.rectangle", &json!({"x": 0, "y": 0, "width": 10, "height": 10})).unwrap();
    let mut run = Recovery::start(&recovery).unwrap();
    run.write(&unsaved, true);
    drop(run);
    wait_for_ended_runs(&recovery);

    let mut app = app(&[a.clone(), b.clone()]);
    let mut ahead = ReadAhead::default();
    for path in [&a, &b, &named] {
        ahead.read_document(path);
    }
    crate::recovery::read_ahead(&recovery, &mut ahead);
    assert_eq!(ahead.len(), 4);
    // Only what was read ahead can open them now.
    for path in [&a, &b, &named] {
        std::fs::remove_file(path).unwrap();
    }
    let copies: Shared = Arc::new(Mutex::new(None));
    opening(vec![named], Some(recovery), Start::Restore).finish(&mut app, &copies, ahead);
    let mut open = names(&app);
    open.sort();
    assert_eq!(open, ["A", "B", "Named", "Scratch"]);
    assert_eq!(app.session.ds().unwrap().doc.name, "Named", "a file named on the command line stays in front");
    assert!(app.session.read_ahead.is_empty() && app.starting.is_none());
    let left = copies.lock().unwrap().take();
    drop(left);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_file_read_ahead_that_does_not_open_says_why_and_the_rest_open() {
    let dir = root("bad");
    let good = saved(&dir, "Good");
    let bad = dir.join("bad.lfig").to_string_lossy().into_owned();
    std::fs::write(&bad, b"not a document").unwrap();
    let mut app = app(&[]);
    let mut ahead = ReadAhead::default();
    ahead.read_document(&bad);
    ahead.read_document(&good);
    let copies: Shared = Arc::new(Mutex::new(None));
    opening(vec![bad, good], None, Start::Fresh).finish(&mut app, &copies, ahead);
    assert_eq!(names(&app), ["Good"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_window_closed_before_its_files_open_keeps_them_for_the_next_start() {
    let dir = root("closed");
    let tab = saved(&dir, "Tab");
    let mut app = app(std::slice::from_ref(&tab));
    app.session.prefs.open_files = vec![tab.clone()];
    let _startup = Startup::new(&mut app, opening(Vec::new(), None, Start::Restore));
    let ctx = egui::Context::default();
    for _ in 0..3 {
        frame(&mut app, &ctx);
    }
    shutdown(&mut app, Some(&dir), None);
    assert_eq!((app.session.prefs.session.tabs(), &app.session.prefs.open_files), (1, &vec![tab]));
    let _ = std::fs::remove_dir_all(dir);
}
