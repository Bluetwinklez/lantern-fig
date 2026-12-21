// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Recovery copies: a run that ends without closing leaves copies of its unsaved documents that the
//! next start opens again (a running app's are left alone); a normal quit leaves nothing.

use std::sync::Arc;

use lantern_fig_engine::Session;
use crate::recovery::COPY_EXTENSION as EXTENSION;
use lantern_fig_engine::doc::{ImageData, ImageLoader};
use serde_json::json;

use crate::recovery::{Recovery, recover, recover_all};

fn root(name: &str) -> std::path::PathBuf {
    let r = std::env::temp_dir().join(format!("lantern-fig-recovery-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&r);
    r
}

fn edited() -> Session {
    let mut s = Session::new();
    s.execute("shape.rectangle", &json!({"x": 0, "y": 0, "width": 10, "height": 10})).unwrap();
    s
}

#[test]
fn a_failed_recovery_write_sets_a_warning_until_reported() {
    let root = root("write-warning");
    let s = edited();
    let mut r = Recovery::start(&root).unwrap();
    let blocked = root.join(std::process::id().to_string()).join(format!("{}.{EXTENSION}", s.docs[0].uid));
    std::fs::create_dir(&blocked).unwrap();

    r.write(&s, true);
    assert!(r.take_write_warning());
    r.write(&s, true);
    assert!(!r.take_write_warning(), "an ongoing failure does not raise another warning");

    std::fs::remove_dir(&blocked).unwrap();
    r.write(&s, true);
    assert!(blocked.is_file(), "recovery retries the same revision");
    assert!(!r.take_write_warning());
    r.finish();
    let _ = std::fs::remove_dir(&root);
}

#[test]
fn a_crashed_runs_unsaved_documents_come_back() {
    let root = root("crash");
    let s = edited();
    let mut r = Recovery::start(&root).unwrap();
    r.write(&s, true);
    // While it runs, another start leaves its copies alone.
    let mut other = Session::empty();
    assert_eq!(recover(&root, &mut other), 0);
    // It ends without closing (the lock goes with the process).
    drop(r);
    let mut next = Session::empty();
    assert_eq!(recover(&root, &mut next), 1);
    let ds = next.docs.first().unwrap();
    assert!(ds.is_dirty() && ds.path.is_none());
    assert_eq!(next.doc().unwrap().node(next.doc().unwrap().pages[0]).map(|p| p.children.len()), Some(1));
    assert!(std::fs::read_dir(&root).unwrap().next().is_some(), "the copy stays until a run has its own");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn copies_follow_saves_and_a_normal_quit_leaves_nothing() {
    let root = root("quit");
    let mut s = edited();
    let mut r = Recovery::start(&root).unwrap();
    r.write(&s, true);
    let dir = std::fs::read_dir(&root).unwrap().flatten().next().unwrap().path();
    let copies =
        |d: &std::path::Path| std::fs::read_dir(d).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == EXTENSION)).count();
    assert_eq!(copies(&dir), 1);
    // Saved: the copy goes.
    s.ds_mut().unwrap().mark_saved();
    r.write(&s, true);
    assert_eq!(copies(&dir), 0);
    // Changes pending while the interval runs: it asks to be woken for them.
    s.execute("shape.rectangle", &json!({"x": 0, "y": 0, "width": 4, "height": 4})).unwrap();
    assert!(r.tick(&s, 0.0).is_none());
    assert!(r.tick(&s, 1.0).is_none(), "copied at 0 s: nothing new");
    s.execute("shape.rectangle", &json!({"x": 9, "y": 0, "width": 4, "height": 4})).unwrap();
    assert!(r.tick(&s, 1.0).is_some_and(|w| w > 0.0));
    r.finish();
    assert!(!dir.exists(), "a normal quit removes the copies");
    let _ = std::fs::remove_dir_all(&root);
}

/// A run that ended without closing, leaving a copy of `s`'s unsaved document: its folder (as
/// another process's).
fn crashed(s: &Session, root: &std::path::Path) -> std::path::PathBuf {
    let mut r = Recovery::start(root).unwrap();
    r.write(s, true);
    drop(r);
    let left = root.join("crashed");
    std::fs::rename(root.join(std::process::id().to_string()), &left).unwrap();
    left
}

fn copies_in(d: &std::path::Path) -> usize {
    std::fs::read_dir(d).map_or(0, |d| d.flatten().filter(|f| f.path().extension().is_some_and(|e| e == EXTENSION)).count())
}

#[test]
fn a_recovery_copy_survives_the_first_save_and_goes_after_the_next_successful_save() {
    for adopted in [false, true] {
        let root = root(if adopted { "save-cycle-adopted" } else { "save-cycle-current" });
        let recovery_root = root.join("Recovery");
        let (mut s, mut r, copy_dir) = if adopted {
            let left = crashed(&edited(), &recovery_root);
            let (s, r) = restart(&recovery_root);
            (s, r, left)
        } else {
            let s = edited();
            let mut r = Recovery::start(&recovery_root).unwrap();
            r.write(&s, true);
            (s, r, recovery_root.join(std::process::id().to_string()))
        };
        assert_eq!(copies_in(&copy_dir), 1);
        let path = root.join("saved.figcraft");
        s.execute("file.saveAs", &json!({"path": path.to_string_lossy()})).unwrap();
        r.tick(&s, 0.0);
        assert_eq!(copies_in(&copy_dir), 1, "the first save keeps the copy");

        let blocked = root.join("missing").join("blocked.figcraft");
        assert!(s.execute("file.saveAs", &json!({"path": blocked.to_string_lossy()})).is_err());
        r.tick(&s, 20.0);
        assert_eq!(copies_in(&copy_dir), 1, "a failed save keeps the copy");

        s.execute("file.save", &json!({})).unwrap();
        r.tick(&s, 21.0);
        assert_eq!(copies_in(&copy_dir), 0, "the next successful save removes the copy");
        let mut reopened = Session::empty();
        reopened.execute("file.open", &json!({"path": path.to_string_lossy()})).unwrap();
        assert_eq!(rectangles(reopened.doc().unwrap()), 1);
        r.finish();
        drop((s, reopened));
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// The next start: the copies come back, and this run's recovery keeps them until it covers them.
fn restart(root: &std::path::Path) -> (Session, Recovery) {
    let mut next = Session::empty();
    let recovered = recover_all(root, &mut next);
    assert_eq!(recovered.copies, 1);
    let mut r = Recovery::start(root).unwrap();
    r.adopt(recovered.waiting);
    (next, r)
}

#[test]
fn a_recovered_copy_stays_until_this_run_has_its_own_copy() {
    let root = root("handoff");
    let left = crashed(&edited(), &root);
    let (next, mut r) = restart(&root);
    assert_eq!(copies_in(&left), 1, "the only copy on disk until this run writes one");
    r.write(&next, true);
    r.tick(&next, 100.0);
    assert!(!left.exists(), "covered by this run's copy, the old one goes");
    assert_eq!(copies_in(&root.join(std::process::id().to_string())), 1);
    r.finish();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn restore_warns_and_keeps_the_old_copy_when_an_image_is_omitted() {
    let root = root("omitted-image");
    let dir = root.join("crashed");
    std::fs::create_dir_all(&dir).unwrap();
    let old = dir.join("1.figcraft");
    let mut doc = lantern_fig_engine::doc::Document::new("Image recovery");
    let bad = b"damaged-image-test-payload";
    doc.images.insert("damaged".into(), ImageData::new(Arc::new(bad.to_vec()), 1, 1));
    doc.images.insert("intact".into(), ImageData::new(Arc::new(vec![1, 2, 3]), 1, 1));
    let mut archive = lantern_fig_format::save_bytes(&doc, None).unwrap();
    // Image payloads are stored. Changing one byte makes the ZIP checksum fail during restore.
    let payload = archive.windows(bad.len()).position(|bytes| bytes == bad.as_slice()).unwrap();
    archive[payload] ^= 0xff;
    std::fs::write(&old, &archive).unwrap();

    let mut session = Session::empty();
    let recovered = recover_all(&root, &mut session);
    assert_eq!(recovered.copies, 1);
    assert!(recovered.warnings.iter().any(|w| w.contains("image damaged") && w.contains("left out")), "{:?}", recovered.warnings);
    let images = &session.doc().unwrap().images;
    assert!(!images.contains_key("damaged"));
    assert!(images["intact"].is_lazy());

    let mut recovery = Recovery::start(&root).unwrap();
    recovery.adopt(recovered.waiting);
    recovery.write(&session, true);
    assert_eq!(copies_in(&root.join(std::process::id().to_string())), 1);
    recovery.settle(&session);
    assert_eq!(std::fs::read(&old).unwrap(), archive, "a partial replacement must leave the source intact");
    assert_eq!(images["intact"].bytes().unwrap().as_slice(), &[1, 2, 3]);
    drop(session);
    recovery.settle(&Session::empty());
    recovery.finish();
    assert_eq!(std::fs::read(&old).unwrap(), archive, "a normal quit must also keep the source");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn recovery_archive_grows_on_disk_while_an_image_is_still_streaming() {
    use std::io::{self, Write};
    use std::sync::atomic::{AtomicU64, Ordering};

    const CHUNK: usize = 64 * 1024;
    const IMAGE_BYTES: u64 = 4 * 1024 * 1024;

    #[derive(Debug)]
    struct Probe {
        dir: std::path::PathBuf,
        staged_bytes: AtomicU64,
    }

    impl ImageLoader for Probe {
        fn store_id(&self) -> u64 {
            1
        }

        fn load(&self, _: &str) -> Option<Arc<Vec<u8>>> {
            None
        }

        fn stream_to(&self, _: &str, out: &mut dyn Write) -> io::Result<bool> {
            let chunk = [0xAB; CHUNK];
            let half = IMAGE_BYTES / (2 * CHUNK as u64);
            for _ in 0..half {
                out.write_all(&chunk)?;
            }
            let size = std::fs::read_dir(&self.dir)?
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|e| e == "tmp"))
                // Opened by path: a directory listing's size lags behind a file still being written on Windows.
                .filter_map(|entry| std::fs::metadata(entry.path()).ok())
                .map(|m| m.len())
                .sum();
            self.staged_bytes.store(size, Ordering::Relaxed);
            for _ in 0..half {
                out.write_all(&chunk)?;
            }
            Ok(true)
        }
    }

    let root = root("stream-size");
    let mut recovery = Recovery::start(&root).unwrap();
    let dir = root.join(std::process::id().to_string());
    let probe = Arc::new(Probe { dir: dir.clone(), staged_bytes: AtomicU64::new(0) });
    let mut session = edited();
    session
        .doc_mut()
        .unwrap()
        .images
        .insert("probe".into(), ImageData::lazy("probe".into(), IMAGE_BYTES, 1, 1, probe.clone()));
    recovery.write(&session, true);
    let staged = probe.staged_bytes.load(Ordering::Relaxed);
    assert!((IMAGE_BYTES / 4..IMAGE_BYTES).contains(&staged), "staged bytes halfway through the image: {staged}");
    let path = dir.join(format!("{}.{EXTENSION}", session.docs[0].uid));
    assert!(std::fs::metadata(&path).unwrap().len() > IMAGE_BYTES);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let restored = lantern_fig_format::load_file_with_versions(&path).unwrap();
    assert_eq!(restored.doc.images["probe"].byte_len(), IMAGE_BYTES);
    drop(restored);
    recovery.finish();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_recovered_copy_stays_while_its_replacement_cant_be_written() {
    let root = root("blocked");
    let left = crashed(&edited(), &root);
    let (next, mut r) = restart(&root);
    // Something is in the way of this run's copy: writing it fails.
    let mine = root.join(std::process::id().to_string()).join(format!("{}.{EXTENSION}", next.docs[0].uid));
    std::fs::create_dir_all(&mine).unwrap();
    r.write(&next, true);
    r.tick(&next, 100.0);
    assert_eq!(copies_in(&left), 1, "kept: the work is nowhere else on disk");
    // Once it can be written, the old copy goes.
    std::fs::remove_dir(&mine).unwrap();
    let mut next = next;
    next.execute("shape.rectangle", &json!({"x": 1, "y": 1, "width": 2, "height": 2})).unwrap();
    r.write(&next, true);
    r.tick(&next, 200.0);
    assert!(!left.exists());
    r.finish();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn without_a_recovery_of_its_own_the_copy_stays_for_the_next_start() {
    let root = root("nocopies");
    crashed(&edited(), &root);
    let mut next = Session::empty();
    let recovered = recover_all(&root, &mut next);
    assert_eq!(recovered.copies, 1);
    // This run couldn't take a folder of its own: it ends (or crashes) with nothing copied.
    drop(recovered);
    let mut after = Session::empty();
    assert_eq!(recover(&root, &mut after), 1, "the work comes back again");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_recovered_copy_goes_once_its_document_is_saved_or_closed() {
    for close in [false, true] {
        let root = root(if close { "closed" } else { "saved" });
        let left = crashed(&edited(), &root);
        let (mut next, mut r) = restart(&root);
        if close {
            next.docs.clear();
        } else {
            next.ds_mut().unwrap().mark_saved();
        }
        r.tick(&next, 0.0);
        assert!(!left.exists(), "close {close}");
        r.finish();
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[test]
fn a_normal_quit_removes_the_recovered_copies_it_took_over() {
    let root = root("quitafter");
    let left = crashed(&edited(), &root);
    let (_, r) = restart(&root);
    // Quitting asked to save or discard every document.
    r.finish();
    assert!(!left.exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn quitting_without_the_unsaved_question_keeps_copies_for_the_next_start() {
    let root = root("quitunasked");
    // macOS's Quit menu: nothing asked, so the unsaved document comes back next time.
    let s = edited();
    Recovery::start(&root).unwrap().quit(&s, false);
    let mut next = Session::empty();
    assert_eq!(recover(&root, &mut next), 1);
    let _ = std::fs::remove_dir_all(&root);
    // Asked (saved or discarded on purpose), or nothing unsaved: nothing is left.
    for (s, asked) in [(edited(), true), (Session::new(), false)] {
        Recovery::start(&root).unwrap().quit(&s, asked);
        assert!(std::fs::read_dir(&root).unwrap().next().is_none(), "asked: {asked}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_run_whose_folder_name_is_still_held_takes_another() {
    let root = root("pidreuse");
    // A crashed run with this process's id whose folder the start still holds (its copy waits).
    let held = root.join(std::process::id().to_string());
    std::fs::create_dir_all(&held).unwrap();
    let lock = std::fs::File::create(held.join("lock")).unwrap();
    lock.try_lock().unwrap();
    let mut r = Recovery::start(&root).expect("a folder of its own");
    let s = edited();
    r.write(&s, true);
    assert_eq!(copies_in(&held), 0);
    let dirs = std::fs::read_dir(&root).unwrap().flatten().filter(|e| e.path() != held).count();
    assert_eq!(dirs, 1);
    r.finish();
    drop(lock);
    let _ = std::fs::remove_dir_all(&root);
}

/// #334: a lock that frees itself is not a run that is still going. A child between its `fork` and
/// its `exec` inherits the run's open descriptors and a `flock` lasts while any descriptor for the
/// file is open, so a crashed run's copies must still come back once that child has exec'd.
#[cfg(unix)]
#[test]
fn a_lock_freed_a_moment_later_is_not_a_run_that_is_still_going() {
    let root = root("fork-window");
    crashed(&edited(), &root);
    // Hold the crashed run's folder lock on a second descriptor, the way a child forked before its
    // exec holds it, and free it shortly after.
    let lock = std::fs::File::options().write(true).create(true).truncate(false).open(root.join("crashed").join("lock")).unwrap();
    lock.try_lock().unwrap();
    let freed = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(10));
        drop(lock);
    });
    // The next start waits for that lock rather than reading the run as still going.
    let mut next = Session::empty();
    assert_eq!(recover(&root, &mut next), 1, "the copies come back once the lock frees itself");
    freed.join().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// The rectangles in `doc`.
fn rectangles(doc: &lantern_fig_engine::doc::Document) -> usize {
    doc.nodes().filter(|n| matches!(n.kind, lantern_fig_engine::doc::NodeKind::Rectangle)).count()
}

/// The documents a crashed run's copies under `root` open as.
fn crash_and_recover(r: Recovery, root: &std::path::Path) -> Session {
    drop(r);
    let mut next = Session::empty();
    assert_eq!(recover(root, &mut next), 1);
    next
}

#[test]
fn recovery_preserves_the_original_path_and_blocks_overwriting_with_missing_images() {
    let recovery_root = root("origin");
    let original_dir = root("original");
    std::fs::create_dir(&original_dir).unwrap();
    let original = original_dir.join("Original.figcraft");
    let mut s = edited();
    s.execute("file.saveAs", &json!({"path": original})).unwrap();
    let original_bytes = std::fs::read(&original).unwrap();
    let tab = s.docs.remove(0).with_images_left_in_file(original.to_str().unwrap(), 2);
    s.docs.push(tab);
    s.execute("shape.rectangle", &json!({"x": 20, "y": 0, "width": 10, "height": 10})).unwrap();

    let mut r = Recovery::start(&recovery_root).unwrap();
    r.write(&s, true);
    let copy = recovery_root.join(std::process::id().to_string()).join(format!("{}.{EXTENSION}", s.docs[0].uid));
    assert!(copy.is_file(), "new recovery archives use the canonical extension");
    let mut next = crash_and_recover(r, &recovery_root);
    let ds = next.ds().unwrap();
    assert!(ds.path.is_none());
    assert!(ds.is_dirty());
    assert_eq!(ds.recovery_origin.as_ref().unwrap().path, original.to_str().unwrap());
    assert_eq!(rectangles(&ds.doc), 2);
    let err = next.execute("file.saveAs", &json!({"path": original, "overwrite": true})).unwrap_err();
    assert!(err.to_string().contains("2 of its images"), "{err}");
    assert_eq!(std::fs::read(&original).unwrap(), original_bytes);
    let _ = std::fs::remove_dir_all(&recovery_root);
    let _ = std::fs::remove_dir_all(&original_dir);
}

#[test]
fn copies_keep_the_version_history_and_branches() {
    // #185: a copy has what a save would write, the latest edits on a branch tab included.
    let root = root("history");
    let mut s = edited();
    s.execute("file.saveVersion", &json!({"name": "v1"})).unwrap();
    s.execute("branch.create", &json!({"name": "Explore"})).unwrap();
    s.execute("shape.rectangle", &json!({"x": 20, "y": 0, "width": 10, "height": 10})).unwrap();
    let mut r = Recovery::start(&root).unwrap();
    r.write(&s, true);
    let next = crash_and_recover(r, &root);
    let ds = next.docs.first().unwrap();
    assert_eq!(ds.versions.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["v1"]);
    assert_eq!(ds.branches.iter().map(|b| (b.name.as_str(), rectangles(&b.head))).collect::<Vec<_>>(), [("Explore", 2)]);
    let _ = std::fs::remove_dir_all(&root);
}

/// The one copy under `root` (the run's folder), read back.
fn copy(root: &std::path::Path) -> lantern_fig_format::Loaded {
    let dir = std::fs::read_dir(root).unwrap().flatten().next().unwrap().path();
    let file = std::fs::read_dir(dir).unwrap().flatten().map(|f| f.path()).find(|f| f.extension().is_some_and(|e| e == EXTENSION)).unwrap();
    lantern_fig_format::load_bytes_with_versions(&std::fs::read(file).unwrap()).unwrap()
}

#[test]
fn a_change_only_on_a_branch_tab_or_to_the_history_is_copied() {
    let root = root("history-only");
    let mut s = edited();
    s.execute("file.saveVersion", &json!({"name": "v1"})).unwrap();
    s.execute("branch.create", &json!({"name": "Explore"})).unwrap();
    for d in &mut s.docs {
        d.mark_saved();
    }
    let mut r = Recovery::start(&root).unwrap();
    // An edit on the branch tab only: the main file has no changes of its own yet.
    s.execute("shape.rectangle", &json!({"x": 20, "y": 0, "width": 10, "height": 10})).unwrap();
    r.write(&s, true);
    assert_eq!(copy(&root).branches.iter().map(|b| rectangles(&b.head)).collect::<Vec<_>>(), [2]);
    s.execute("shape.rectangle", &json!({"x": 40, "y": 0, "width": 10, "height": 10})).unwrap();
    r.write(&s, true);
    assert_eq!(copy(&root).branches.iter().map(|b| rectangles(&b.head)).collect::<Vec<_>>(), [3]);
    // A version renamed on the main file leaves its document as it was.
    s.execute("doc.switch", &json!({"index": 0})).unwrap();
    r.write(&s, true);
    let id = s.docs[0].versions[0].id.clone();
    s.execute("version.rename", &json!({"id": id, "name": "v1 (renamed)"})).unwrap();
    r.write(&s, true);
    assert_eq!(copy(&root).versions.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["v1 (renamed)"]);
    r.finish();
    let _ = std::fs::remove_dir_all(&root);
}

fn slow_write(path: std::path::PathBuf) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        std::fs::write(path, b"stale").is_ok()
    })
}

#[test]
fn saving_or_closing_waits_for_a_slow_write_so_the_copy_does_not_come_back() {
    let root = root("slow-cleanup");
    let mut s = edited();
    let mut r = Recovery::start(&root).unwrap();
    let dir = std::fs::read_dir(&root).unwrap().flatten().next().unwrap().path();
    let uid = s.docs[0].uid;
    let copy = dir.join(format!("{uid}.{EXTENSION}"));
    r.hold(uid, 1, slow_write(copy.clone()));
    s.ds_mut().unwrap().mark_saved();
    r.write(&s, false);
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert!(!copy.exists(), "a saved document's copy stays removed");
    // Closed: the same.
    let s = edited();
    let uid = s.docs[0].uid;
    let copy = dir.join(format!("{uid}.{EXTENSION}"));
    r.hold(uid, 1, slow_write(copy.clone()));
    r.write(&Session::empty(), false);
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert!(!copy.exists(), "a closed document's copy stays removed");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn quitting_without_asking_ends_a_closed_documents_cleanup_first() {
    // A closed document's cancelled write is still running when Quit copies the unsaved one.
    // Quit waits for that cleanup: past the exit, its copy would stay and reopen next start.
    let root = root("quit-drain");
    let s = edited();
    let mut r = Recovery::start(&root).unwrap();
    let dir = std::fs::read_dir(&root).unwrap().flatten().next().unwrap().path();
    let closed = s.docs[0].uid + 1000;
    let copy = dir.join(format!("{closed}.{EXTENSION}"));
    let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (writer_copy, writer_ended) = (copy.clone(), std::sync::Arc::clone(&ended));
    r.hold(
        closed,
        1,
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let ok = std::fs::write(writer_copy, b"stale").is_ok();
            writer_ended.store(true, std::sync::atomic::Ordering::Release);
            ok
        }),
    );
    r.write(&s, false);
    r.quit(&s, false);
    assert!(ended.load(std::sync::atomic::Ordering::Acquire), "quit waited for the cancelled write");
    assert!(!copy.exists(), "the closed document's copy was removed before the exit");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_copy_made_after_a_dropped_one_is_not_removed_with_it() {
    let root = root("recopy");
    let mut s = edited();
    let mut r = Recovery::start(&root).unwrap();
    let dir = std::fs::read_dir(&root).unwrap().flatten().next().unwrap().path();
    let uid = s.docs[0].uid;
    let copy = dir.join(format!("{uid}.{EXTENSION}"));
    let (go, held) = std::sync::mpsc::channel::<()>();
    let to = copy.clone();
    r.hold(
        uid,
        1,
        std::thread::spawn(move || {
            let _ = held.recv();
            std::fs::write(to, b"stale").is_ok()
        }),
    );
    // Saved while its copy is still being written: the copy is dropped once that write ends.
    s.ds_mut().unwrap().mark_saved();
    r.write(&s, false);
    s.execute("shape.rectangle", &json!({"x": 20, "y": 0, "width": 10, "height": 10})).unwrap();
    r.write(&s, false);
    assert!(!r.copying(uid), "the replacement waits for the cleanup");
    go.send(()).unwrap();
    r.write(&s, true);
    assert!(std::fs::read(&copy).is_ok_and(|b| b != b"stale"), "the new edit's copy is kept");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_emergency_save_waits_for_the_write_in_flight_and_copies_the_newest_revision() {
    let root = root("slow-emergency");
    let s = edited();
    let mut r = Recovery::start(&root).unwrap();
    let dir = std::fs::read_dir(&root).unwrap().flatten().next().unwrap().path();
    let uid = s.docs[0].uid;
    let copy = dir.join(format!("{uid}.{EXTENSION}"));
    r.hold(uid, 0, slow_write(copy.clone()));
    r.write(&s, true);
    assert!(std::fs::read(&copy).is_ok_and(|b| b != b"stale"), "the newest revision replaced the slow write");
    let _ = std::fs::remove_dir_all(&root);
}

/// The files with the canonical native extension in the run folder under `root`.
fn copy_count(root: &std::path::Path) -> usize {
    let Some(dir) = std::fs::read_dir(root).unwrap().flatten().next().map(|e| e.path()) else { return 0 };
    std::fs::read_dir(dir).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == EXTENSION)).count()
}

/// A folder at the path of `s`'s first document's copy in the run folder under `root`.
fn blocked_copy(root: &std::path::Path, s: &Session) -> std::path::PathBuf {
    let dir = std::fs::read_dir(root).unwrap().flatten().next().unwrap().path();
    let blocker = dir.join(format!("{}.{EXTENSION}", s.docs[0].uid));
    std::fs::create_dir(&blocker).unwrap();
    blocker
}

#[test]
fn a_copy_that_failed_is_tried_again_without_another_edit() {
    let root = root("retry");
    let s = edited();
    let mut r = Recovery::start(&root).unwrap();
    // A folder where the copy goes makes its write fail on every platform (renaming the run folder
    // away fails on Windows, where the run's lock file keeps it open).
    let blocker = blocked_copy(&root, &s);
    r.write(&s, true);
    std::fs::remove_dir(&blocker).unwrap();
    // Nothing was edited since: the same revision still has to be copied.
    r.write(&s, true);
    assert_eq!(copy_count(&root), 1, "the failed revision was copied again");
    r.finish();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_background_copy_that_failed_is_tried_again_without_another_edit() {
    let root = root("retry-bg");
    let s = edited();
    let mut r = Recovery::start(&root).unwrap();
    let blocker = blocked_copy(&root, &s);
    r.write(&s, false);
    // Let the failing write end before the way is clear again.
    std::thread::sleep(std::time::Duration::from_millis(300));
    std::fs::remove_dir(&blocker).unwrap();
    for _ in 0..50 {
        r.write(&s, false);
        if copy_count(&root) == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(copy_count(&root), 1, "the failed revision was copied again");
    r.finish();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_copy_made_while_a_version_is_previewed_is_of_the_file_not_the_version() {
    let root = root("preview");
    let mut s = edited();
    s.execute("file.saveVersion", &json!({"name": "v1"})).unwrap();
    s.execute("shape.rectangle", &json!({"x": 20, "y": 0, "width": 10, "height": 10})).unwrap();
    // The one-rectangle version shows in place of the two-rectangle file.
    s.execute("version.preview", &json!({"index": 0})).unwrap();
    assert_eq!(rectangles(s.doc().unwrap()), 1, "the preview shows");
    assert!(s.ds().unwrap().is_dirty(), "the file itself still has unsaved changes");
    let mut r = Recovery::start(&root).unwrap();
    r.write(&s, true);
    let next = crash_and_recover(r, &root);
    assert_eq!(rectangles(next.doc().unwrap()), 2, "the file comes back, not the version shown");
    assert_eq!(next.docs[0].versions.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["v1"]);
    let _ = std::fs::remove_dir_all(&root);
}
