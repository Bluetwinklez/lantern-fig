// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Native saves and experimental `.fig` copies preserve each other's file state.

use std::path::PathBuf;
use std::sync::Arc;

use lantern_fig_format::Version;
use serde_json::{Value, json};

use crate::{DocState, EngineError, Session};

struct SaveFiles {
    dir: PathBuf,
    files: Vec<PathBuf>,
}

impl SaveFiles {
    fn new() -> Self {
        // Tests run in parallel and the clock can read the same for two of them (macOS counts
        // microseconds), so a counter keeps their folders apart.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("lantern-fig-save-formats-{}-{stamp}-{n}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        Self { dir, files: Vec::new() }
    }

    fn path(&mut self, name: &str) -> PathBuf {
        let path = self.dir.join(name);
        self.files.push(path.clone());
        path
    }
}

impl Drop for SaveFiles {
    fn drop(&mut self) {
        for path in &self.files {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_dir(path);
        }
        let _ = std::fs::remove_dir(&self.dir);
    }
}

fn rect(s: &mut Session, name: &str) {
    s.execute("shape.rectangle", &json!({"name": name, "x": 10, "y": 20, "width": 30, "height": 40})).unwrap();
}

fn archive_format(bytes: &[u8]) -> Value {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let document: Value = serde_json::from_reader(archive.by_name("document.json").unwrap()).unwrap();
    document["format"].clone()
}

#[test]
fn legacy_native_file_saves_as_lfig_and_round_trips() {
    let mut files = SaveFiles::new();
    let legacy = files.path("Glass and vectors.figcraft");
    let new = files.path("Glass and vectors.lfig");
    let fixture = include_bytes!("../../../examples/glass-and-vectors.figcraft");
    assert_eq!(archive_format(fixture), "figcraft");
    std::fs::write(&legacy, fixture).unwrap();

    let mut session = Session::empty();
    session.execute("file.open", &json!({"path": legacy})).unwrap();
    assert_eq!(session.ds().unwrap().path.as_deref(), legacy.to_str());
    assert_eq!(session.ds().unwrap().doc.name, "Glass and vectors");
    rect(&mut session, "Round-trip rectangle");

    // The normal Save As path adds the canonical extension and keeps the source.
    let saved = session.execute("file.saveAs", &json!({"path": new.with_extension("")})).unwrap();
    assert_eq!(saved["path"].as_str(), new.to_str());
    assert_eq!(std::fs::read(&legacy).unwrap().as_slice(), &fixture[..]);
    assert_eq!(archive_format(&std::fs::read(&new).unwrap()), "lantern-fig");

    let mut reopened = Session::empty();
    reopened.execute("file.open", &json!({"path": new})).unwrap();
    assert_eq!(reopened.ds().unwrap().path.as_deref(), new.to_str());
    assert!(reopened.ds().unwrap().doc.nodes().any(|node| node.name == "Round-trip rectangle"));
    assert_eq!(reopened.ds().unwrap().doc.node_count(), session.ds().unwrap().doc.node_count());
    let download = reopened.execute("file.saveAs", &json!({"data": true})).unwrap();
    assert_eq!(download["name"], "Glass and vectors.lfig");
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, download["data"].as_str().unwrap()).unwrap();
    assert_eq!(archive_format(&bytes), "lantern-fig");

    // In-place Save retains the legacy name, even when a canonical sibling already exists.
    let sibling = std::fs::read(&new).unwrap();
    reopened.execute("file.open", &json!({"path": legacy})).unwrap();
    rect(&mut reopened, "Legacy edit");
    let saved = reopened.execute("file.save", &json!({})).unwrap();
    assert_eq!(saved["path"].as_str(), legacy.to_str());
    assert_eq!(archive_format(&std::fs::read(&legacy).unwrap()), "lantern-fig");
    assert_eq!(std::fs::read(&new).unwrap(), sibling);
}

#[test]
fn download_keeps_the_name_of_a_picked_legacy_file() {
    let mut s = Session::empty();
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, include_bytes!("../../../examples/glass-and-vectors.figcraft"));
    s.execute("file.open", &json!({"name": "Picked.FIGCRAFT", "data": data})).unwrap();

    let saved = s.execute("file.saveAs", &json!({"data": true})).unwrap();
    assert_eq!(saved["name"], "Picked.FIGCRAFT");
    let save_as = s.execute("file.saveAs", &json!({"data": true, "newName": true})).unwrap();
    assert_eq!(save_as["name"], "Glass and vectors.lfig");
}

#[test]
fn saving_a_json_document_uses_save_as_and_leaves_the_source_parseable() {
    let mut files = SaveFiles::new();
    let source = files.path("design.JSON");
    let native = files.path("design.lfig");
    let original = Session::new();
    let contents = lantern_fig_format::to_json(original.doc().unwrap()).unwrap();
    let bytes = serde_json::to_vec_pretty(&contents).unwrap();
    std::fs::write(&source, &bytes).unwrap();

    let mut session = Session::empty();
    session.execute("file.open", &json!({"path": source})).unwrap();
    rect(&mut session, "Saved edit");
    assert!(matches!(session.execute("file.save", &json!({})), Err(EngineError::Disabled(..))));
    assert_eq!(session.ui_requests.last().unwrap().kind, "dialog.saveAs");
    assert!(session.ds().unwrap().is_dirty());
    assert!(session.execute("file.saveAs", &json!({"path": source, "overwrite": true})).is_err());
    session.execute("file.saveAs", &json!({"path": native})).unwrap();

    let saved_source = std::fs::read(&source).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&saved_source).unwrap(), contents);
    assert_eq!(saved_source, bytes);
    let mut reopened = Session::empty();
    reopened.execute("file.open", &json!({"path": native})).unwrap();
    assert!(reopened.doc().unwrap().nodes().any(|node| node.name == "Saved edit"));
}

#[cfg(unix)]
#[test]
fn saving_through_a_native_alias_leaves_the_json_target_parseable() {
    let mut files = SaveFiles::new();
    let source = files.path("design.JSON");
    let alias = files.path("design.lfig");
    let original = Session::new();
    let contents = lantern_fig_format::to_json(original.doc().unwrap()).unwrap();
    let bytes = serde_json::to_vec_pretty(&contents).unwrap();
    std::fs::write(&source, &bytes).unwrap();
    std::os::unix::fs::symlink(&source, &alias).unwrap();

    let mut session = Session::empty();
    session.execute("file.open", &json!({"path": alias})).unwrap();
    rect(&mut session, "Unsaved edit");
    let error = session.execute("file.save", &json!({})).unwrap_err();
    assert!(error.to_string().contains("choose Save as"));
    assert!(session.ds().unwrap().is_dirty());
    let saved_source = std::fs::read(&source).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&saved_source).unwrap(), contents);
    assert_eq!(saved_source, bytes);
    assert!(std::fs::symlink_metadata(&alias).unwrap().file_type().is_symlink());
}

fn assert_versions_unchanged(after: &[Version], before: &[Version]) {
    assert_eq!(after.len(), before.len());
    for (after, before) in after.iter().zip(before) {
        assert_eq!(
            (&after.id, &after.name, &after.description, after.time, after.auto),
            (&before.id, &before.name, &before.description, before.time, before.auto)
        );
        assert_eq!(*after.document().unwrap(), *before.document().unwrap());
    }
}

fn assert_save_state_unchanged(s: &Session, before: &DocState, recent: &[String]) {
    let after = s.ds().unwrap();
    assert_eq!(after.path, before.path);
    assert_eq!(after.is_dirty(), before.is_dirty());
    assert_eq!(after.versions_changed, before.versions_changed);
    assert!(Arc::ptr_eq(&after.doc, &before.doc));
    assert!(Arc::ptr_eq(&after.saved_doc, &before.saved_doc));
    assert_eq!(
        after.preview.as_ref().map(|p| (&p.id, &p.name, p.time, &p.selection, p.page)),
        before.preview.as_ref().map(|p| (&p.id, &p.name, p.time, &p.selection, p.page))
    );
    if let (Some(after), Some(before)) = (&after.preview, &before.preview) {
        assert!(Arc::ptr_eq(&after.doc, &before.doc));
    }
    assert_eq!((&after.selection, after.page), (&before.selection, before.page));
    assert_versions_unchanged(&after.versions, &before.versions);
    assert_eq!(after.branches.len(), before.branches.len());
    for (after, before) in after.branches.iter().zip(&before.branches) {
        assert_eq!(
            (&after.id, &after.name, after.time, after.client, after.state),
            (&before.id, &before.name, before.time, before.client, before.state)
        );
        assert_eq!(*after.base, *before.base);
        assert_eq!(*after.head, *before.head);
        assert_versions_unchanged(&after.versions, &before.versions);
    }
    for (after, before) in [(&after.history.undo, &before.history.undo), (&after.history.redo, &before.history.redo)] {
        assert_eq!(after.len(), before.len());
        for (after, before) in after.iter().zip(before) {
            assert_eq!((&after.label, &after.selection, after.page), (&before.label, &before.selection, before.page));
            assert!(Arc::ptr_eq(&after.doc, &before.doc));
        }
    }
    assert_eq!(s.prefs.recent_files, recent);
}

#[test]
fn saving_to_another_file_names_the_document_after_it() {
    let mut files = SaveFiles::new();
    let path = files.path("Redis.figcraft");
    let copy = files.path("Redis copy.figcraft");
    let manual_copy = files.path("Other.figcraft");
    let mut s = Session::new();
    s.execute("file.saveAs", &json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(s.ds().unwrap().doc.name, "Redis");
    assert!(!s.ds().unwrap().is_dirty());
    assert_eq!(lantern_fig_format::load_bytes(&std::fs::read(&path).unwrap()).unwrap().0.name, "Redis");

    let mut reopened = Session::empty();
    reopened.execute("file.open", &json!({"path": path.to_string_lossy()})).unwrap();
    assert_eq!(reopened.ds().unwrap().doc.name, "Redis");

    s.execute("file.saveAs", &json!({"path": copy.to_string_lossy()})).unwrap();
    assert_eq!(s.ds().unwrap().doc.name, "Redis copy");
    s.execute("file.rename", &json!({"name": "Chosen: title"})).unwrap();
    s.execute("file.save", &json!({})).unwrap();
    assert_eq!(s.ds().unwrap().doc.name, "Chosen: title", "saving to the same file keeps a name given here");
    s.execute("file.saveAs", &json!({"path": manual_copy.to_string_lossy()})).unwrap();
    assert_eq!(s.ds().unwrap().doc.name, "Other", "a name given here too");
    assert_eq!(lantern_fig_format::load_bytes(&std::fs::read(&manual_copy).unwrap()).unwrap().0.name, "Other");

    // A file without one on disk yet: imported, here with its source's name.
    let imported = files.path("Imported.figcraft");
    let mut i = Session::new();
    i.execute("file.rename", &json!({"name": "ШИМ"})).unwrap();
    i.execute("file.saveAs", &json!({"path": imported.to_string_lossy()})).unwrap();
    assert_eq!(i.ds().unwrap().doc.name, "Imported");
}

#[test]
fn opening_an_older_file_uses_its_filename_only_for_the_default_title() {
    let mut files = SaveFiles::new();
    let old_path = files.path("Redis.figcraft");
    let named_path = files.path("Other.figcraft");
    let mut original = Session::new();
    std::fs::write(&old_path, crate::cmd::file::file_bytes(original.ds().unwrap()).unwrap()).unwrap();
    original.execute("file.rename", &json!({"name": "Chosen title"})).unwrap();
    std::fs::write(&named_path, crate::cmd::file::file_bytes(original.ds().unwrap()).unwrap()).unwrap();

    let mut reopened = Session::empty();
    reopened.execute("file.open", &json!({"path": old_path.to_string_lossy()})).unwrap();
    assert_eq!(reopened.ds().unwrap().doc.name, "Redis");
    reopened.execute("file.open", &json!({"path": named_path.to_string_lossy()})).unwrap();
    assert_eq!(reopened.ds().unwrap().doc.name, "Chosen title");
}

fn read_fig(path: &std::path::Path, result: &Value) -> lantern_fig_doc::Document {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(result["format"], "fig");
    assert_eq!(result["bytes"], bytes.len());
    assert!(result["warnings"].is_array());
    assert!(lantern_fig_format::load_bytes(&bytes).is_err(), "a .fig copy must not contain native Lantern Fig data");
    lantern_fig_format::fig::import(&bytes, "Copy").unwrap().0
}

#[test]
fn fig_export_keeps_native_path_dirty_state_and_history() {
    let mut files = SaveFiles::new();
    let native = files.path("design.figcraft");
    let copy = files.path("copy.fig");
    let mut s = Session::new();
    rect(&mut s, "Saved rectangle");
    s.execute("file.saveAs", &json!({"path": native.to_string_lossy()})).unwrap();
    let saved = std::fs::read(&native).unwrap();
    rect(&mut s, "New rectangle");
    s.execute("comment.add", &json!({"x": 0, "y": 0, "text": "Copy warning"})).unwrap();
    s.execute("file.saveVersion", &json!({"name": "Before copy"})).unwrap();
    rect(&mut s, "Undone rectangle");
    s.undo().unwrap();
    let before = s.ds().unwrap().clone();
    let recent = s.prefs.recent_files.clone();
    assert!(before.is_dirty());
    assert!(!before.history.redo.is_empty());

    let result = s.execute("file.export", &json!({"path": copy.to_string_lossy()})).unwrap();
    let imported = read_fig(&copy, &result);
    assert!(imported.nodes().any(|n| n.name == "New rectangle"));
    assert!(!imported.nodes().any(|n| n.name == "Undone rectangle"));
    assert!(result["warnings"].as_array().unwrap().iter().any(|w| w == "comments were left out"));
    assert_save_state_unchanged(&s, &before, &recent);
    assert_eq!(std::fs::read(&native).unwrap(), saved);

    s.execute("file.save", &json!({})).unwrap();
    assert!(!s.ds().unwrap().is_dirty());
    assert_eq!(s.ds().unwrap().path.as_deref(), native.to_str());
    let persisted = lantern_fig_format::load_bytes_with_versions(&std::fs::read(&native).unwrap()).unwrap();
    assert!(persisted.doc.nodes().any(|n| n.name == "New rectangle"));
    assert_eq!(persisted.versions[0].name, "Before copy");
    assert_eq!(std::fs::read(&copy).unwrap().len(), result["bytes"].as_u64().unwrap() as usize);
}

#[test]
fn unsaved_fig_copy_remains_unsaved() {
    let mut files = SaveFiles::new();
    let copy = files.path("unsaved.fig");
    let mut s = Session::new();
    rect(&mut s, "Unsaved rectangle");
    let before = s.ds().unwrap().clone();
    let recent = s.prefs.recent_files.clone();
    let result = s.execute("file.export", &json!({"path": copy.to_string_lossy()})).unwrap();
    assert!(read_fig(&copy, &result).nodes().any(|n| n.name == "Unsaved rectangle"));
    assert_save_state_unchanged(&s, &before, &recent);
    assert!(matches!(s.execute("file.save", &json!({})), Err(EngineError::Disabled(..))));
    assert_eq!(s.ui_requests.last().unwrap().kind, "dialog.saveAs");
}

#[test]
fn empty_document_fig_copy_keeps_clean_state() {
    let mut files = SaveFiles::new();
    let copy = files.path("empty.fig");
    let mut s = Session::new();
    let before = s.ds().unwrap().clone();
    assert!(!before.is_dirty());
    let result = s.execute("file.export", &json!({"path": copy.to_string_lossy()})).unwrap();
    let imported = read_fig(&copy, &result);
    assert_eq!(imported.pages.len(), 1);
    assert_eq!(imported.node_count(), 1);
    assert_save_state_unchanged(&s, &before, &[]);
}

#[test]
fn fig_export_accepts_uppercase_extension() {
    let mut files = SaveFiles::new();
    for (index, command) in ["file.save", "file.saveAs"].into_iter().enumerate() {
        let copy = files.path(&format!("copy-{index}.FIG"));
        let mut s = Session::new();
        rect(&mut s, command);
        let before = s.ds().unwrap().clone();
        let params = json!({"path": copy.to_string_lossy()});
        assert!(s.execute(command, &params).is_err());
        assert!(!copy.exists());
        assert_save_state_unchanged(&s, &before, &[]);
        let result = s.execute("file.export", &params).unwrap();
        assert!(read_fig(&copy, &result).nodes().any(|n| n.name == command));
        assert_save_state_unchanged(&s, &before, &[]);
    }
}

#[test]
fn fig_copy_from_branch_exports_active_document_without_saving_main() {
    let mut files = SaveFiles::new();
    let native = files.path("main.figcraft");
    let copy = files.path("branch.fig");
    let mut s = Session::new();
    rect(&mut s, "Main rectangle");
    s.execute("file.save", &json!({"path": native.to_string_lossy()})).unwrap();
    let saved = std::fs::read(&native).unwrap();
    s.execute("branch.create", &json!({"name": "Explore"})).unwrap();
    rect(&mut s, "Branch rectangle");
    s.execute("file.saveVersion", &json!({"name": "Branch version"})).unwrap();
    // Branch edits normally sync to main before commands; capture that state before exporting.
    s.execute("branch.list", &json!({})).unwrap();
    let branch = s.ds().unwrap().clone();
    let main = s.docs[0].clone();
    let recent = s.prefs.recent_files.clone();

    let result = s.execute("file.export", &json!({"path": copy.to_string_lossy()})).unwrap();
    assert!(read_fig(&copy, &result).nodes().any(|n| n.name == "Branch rectangle"));
    assert_save_state_unchanged(&s, &branch, &recent);
    assert_eq!(s.docs[0].path, main.path);
    assert_eq!(s.docs[0].is_dirty(), main.is_dirty());
    assert!(Arc::ptr_eq(&s.docs[0].saved_doc, &main.saved_doc));
    assert!(Arc::ptr_eq(&s.docs[0].doc, &main.doc));
    assert_eq!(std::fs::read(&native).unwrap(), saved);

    s.execute("file.save", &json!({})).unwrap();
    let persisted = lantern_fig_format::load_bytes_with_versions(&std::fs::read(&native).unwrap()).unwrap();
    assert!(!persisted.doc.nodes().any(|n| n.name == "Branch rectangle"));
    assert!(persisted.branches[0].head.nodes().any(|n| n.name == "Branch rectangle"));
    assert_eq!(persisted.branches[0].versions.last().unwrap().name, "Branch version");
    assert!(!s.ds().unwrap().is_dirty());
    assert!(!s.docs[0].is_dirty());
}

#[test]
fn fig_copy_write_failure_keeps_save_state() {
    let mut files = SaveFiles::new();
    let blocked = files.path("blocked.fig");
    std::fs::create_dir(&blocked).unwrap();
    let missing = files.path("missing/copy.fig");
    let mut s = Session::new();
    rect(&mut s, "Kept rectangle");
    s.execute("file.saveVersion", &json!({"name": "Kept version"})).unwrap();
    rect(&mut s, "Later rectangle");
    s.execute("version.preview", &json!({"index": 0})).unwrap();
    let before = s.ds().unwrap().clone();
    for command in ["file.save", "file.saveAs"] {
        for path in [&blocked, &missing] {
            let params = json!({"path": path.to_string_lossy()});
            assert!(s.execute(command, &params).is_err());
            assert!(s.execute("file.export", &params).is_err());
            assert_save_state_unchanged(&s, &before, &[]);
            assert!(!PathBuf::from(format!("{}.tmp-lantern-fig", path.display())).exists());
        }
    }
}

#[test]
fn save_as_without_extension_stays_native() {
    let mut files = SaveFiles::new();
    let requested = files.dir.join("native");
    let native = files.path("native.lfig");
    let mut s = Session::new();
    rect(&mut s, "Native rectangle");
    let result = s.execute("file.saveAs", &json!({"path": requested.to_string_lossy()})).unwrap();
    assert_eq!(result["path"], native.to_string_lossy().as_ref());
    assert_eq!(s.ds().unwrap().path.as_deref(), native.to_str());
    assert!(!s.ds().unwrap().is_dirty());
    assert!(!requested.exists());
    let loaded = lantern_fig_format::load_bytes(&std::fs::read(native).unwrap()).unwrap();
    assert!(loaded.0.nodes().any(|n| n.name == "Native rectangle"));
}

#[test]
fn save_requires_a_native_destination_and_explicit_foreign_overwrite() {
    let mut files = SaveFiles::new();
    let mut s = Session::new();
    rect(&mut s, "Local edit");
    let before = s.ds().unwrap().clone();
    for command in ["file.save", "file.saveAs"] {
        for name in ["victim.png", "victim.txt", "foreign.lfig"] {
            let path = files.path(name);
            std::fs::write(&path, b"original contents").unwrap();
            assert!(s.execute(command, &json!({"path": path, "overwrite": false})).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), b"original contents");
            assert_save_state_unchanged(&s, &before, &[]);
        }
    }
    let path = files.dir.join("foreign.lfig");
    s.execute("file.saveAs", &json!({"path": path, "overwrite": true})).unwrap();
    assert!(lantern_fig_format::load_file_with_versions(&path).is_ok());
}

#[test]
fn fig_copy_of_version_preview_keeps_visible_version_and_save_state() {
    let mut files = SaveFiles::new();
    for (index, command) in ["file.save", "file.saveAs"].into_iter().enumerate() {
        let native = files.path(&format!("current-{index}.figcraft"));
        let copy = files.path(&format!("version-{index}.FIG"));
        let mut s = Session::new();
        rect(&mut s, "A");
        s.execute("file.saveVersion", &json!({"name": "A only"})).unwrap();
        s.execute("file.save", &json!({"path": native.to_string_lossy()})).unwrap();
        let saved = std::fs::read(&native).unwrap();
        rect(&mut s, "B");
        s.execute("version.preview", &json!({"index": 0})).unwrap();
        let before = s.ds().unwrap().clone();
        let recent = s.prefs.recent_files.clone();
        assert!(before.preview.is_some());
        assert!(before.is_dirty());

        let params = json!({"path": copy.to_string_lossy()});
        assert!(s.execute(command, &params).is_err());
        assert!(!copy.exists());
        assert_save_state_unchanged(&s, &before, &recent);
        let result = s.execute("file.export", &params).unwrap();
        let imported = read_fig(&copy, &result);
        assert!(imported.nodes().any(|n| n.name == "A"));
        assert!(!imported.nodes().any(|n| n.name == "B"), "the copy must export the version shown");
        assert_save_state_unchanged(&s, &before, &recent);
        assert_eq!(std::fs::read(&native).unwrap(), saved);
        s.execute("version.exitPreview", &json!({})).unwrap();
        assert!(s.doc().unwrap().nodes().any(|n| n.name == "B"));
    }
}

#[test]
fn pending_save_choice_keeps_version_preview() {
    let mut files = SaveFiles::new();
    for (index, (command, native_path)) in [("file.saveAs", false), ("file.saveAs", true), ("file.save", false)].into_iter().enumerate() {
        let mut s = Session::new();
        rect(&mut s, "A");
        s.execute("file.saveVersion", &json!({"name": "A only"})).unwrap();
        if native_path {
            let native = files.path(&format!("saved-{index}.figcraft"));
            s.execute("file.save", &json!({"path": native.to_string_lossy()})).unwrap();
        }
        rect(&mut s, "B");
        s.execute("version.preview", &json!({"index": 0})).unwrap();
        let before = s.ds().unwrap().clone();
        let recent = s.prefs.recent_files.clone();
        assert!(matches!(s.execute(command, &json!({})), Err(EngineError::Disabled(..))));
        assert_eq!(s.ui_requests.last().unwrap().kind, "dialog.saveAs");
        assert_save_state_unchanged(&s, &before, &recent);
    }
}

#[test]
fn native_save_from_version_preview_writes_current_document() {
    let mut files = SaveFiles::new();
    for (index, (command, explicit)) in [("file.save", false), ("file.save", true), ("file.saveAs", true)].into_iter().enumerate() {
        let native = files.path(&format!("native-version-{index}.figcraft"));
        let mut s = Session::new();
        rect(&mut s, "A");
        s.execute("file.saveVersion", &json!({"name": "A only"})).unwrap();
        s.execute("file.save", &json!({"path": native.to_string_lossy()})).unwrap();
        rect(&mut s, "B");
        s.execute("version.preview", &json!({"index": 0})).unwrap();
        let undo = s.ds().unwrap().history.undo.len();
        let params = if explicit { json!({"path": native.to_string_lossy()}) } else { json!({}) };
        s.execute(command, &params).unwrap();
        assert!(s.ds().unwrap().preview.is_none());
        assert!(!s.ds().unwrap().is_dirty());
        assert_eq!(s.ds().unwrap().history.undo.len(), undo);
        assert_eq!(s.ds().unwrap().path.as_deref(), native.to_str());
        let loaded = lantern_fig_format::load_bytes_with_versions(&std::fs::read(&native).unwrap()).unwrap();
        assert!(loaded.doc.nodes().any(|n| n.name == "A"));
        assert!(loaded.doc.nodes().any(|n| n.name == "B"));
        assert!(!loaded.versions[0].document().unwrap().nodes().any(|n| n.name == "B"));
    }
}

#[test]
fn implicit_save_protects_legacy_fig_destination() {
    let mut files = SaveFiles::new();
    for (index, command) in ["file.save", "file.saveAs"].into_iter().enumerate() {
        let legacy = files.path(&format!("legacy-{index}.FIG"));
        let native = files.path(&format!("corrected-{index}.figcraft"));
        let mut s = Session::new();
        rect(&mut s, "A");
        s.execute("file.saveVersion", &json!({"name": "A only"})).unwrap();
        // Earlier builds could write native data under .fig; keep those bytes safe on plain Save.
        let sentinel = crate::cmd::file::file_bytes(s.ds().unwrap()).unwrap();
        std::fs::write(&legacy, &sentinel).unwrap();
        s.ds_mut().unwrap().path = Some(legacy.to_string_lossy().into_owned());
        s.ds_mut().unwrap().mark_saved();
        rect(&mut s, "B");
        s.execute("version.preview", &json!({"index": 0})).unwrap();
        let before = s.ds().unwrap().clone();
        let recent = s.prefs.recent_files.clone();

        assert!(matches!(s.execute("file.save", &json!({})), Err(EngineError::Disabled(..))));
        assert_eq!(s.ui_requests.last().unwrap().kind, "dialog.saveAs");
        assert_save_state_unchanged(&s, &before, &recent);
        assert_eq!(std::fs::read(&legacy).unwrap(), sentinel);

        s.execute(command, &json!({"path": native.to_string_lossy()})).unwrap();
        assert!(s.ds().unwrap().preview.is_none());
        assert!(!s.ds().unwrap().is_dirty());
        assert_eq!(s.ds().unwrap().path.as_deref(), native.to_str());
        let loaded = lantern_fig_format::load_bytes_with_versions(&std::fs::read(&native).unwrap()).unwrap();
        assert!(loaded.doc.nodes().any(|n| n.name == "A"));
        assert!(loaded.doc.nodes().any(|n| n.name == "B"));
        assert_eq!(loaded.versions[0].name, "A only");
        rect(&mut s, "C");
        s.execute("file.save", &json!({})).unwrap();
        let loaded = lantern_fig_format::load_bytes(&std::fs::read(&native).unwrap()).unwrap();
        assert!(loaded.0.nodes().any(|n| n.name == "C"));
        assert_eq!(std::fs::read(&legacy).unwrap(), sentinel);
    }
}
