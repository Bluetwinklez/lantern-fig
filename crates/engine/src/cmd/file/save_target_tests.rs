// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! `file.save` / `file.saveAs` write native files only, and never over a file that isn't the tab's own.
#![cfg(not(target_arch = "wasm32"))]

use super::*;

fn dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lantern-fig-engine-save-target-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn session() -> Session {
    let mut s = Session::new();
    s.execute("shape.rectangle", &json!({"width": 10, "height": 10})).unwrap();
    s
}

fn p(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

#[test]
fn saving_to_a_foreign_extension_is_refused_and_leaves_the_file_alone() {
    let d = dir("foreign-ext");
    for cmd in ["file.save", "file.saveAs"] {
        for name in ["victim.png", "victim.txt"] {
            let victim = d.join(name);
            std::fs::write(&victim, b"innocent").unwrap();
            let mut s = session();
            assert!(s.execute(cmd, &json!({"path": p(&victim)})).is_err(), "{cmd} {name}");
            assert!(s.execute(cmd, &json!({"path": p(&victim), "overwrite": true})).is_err(), "{cmd} {name} with overwrite");
            assert_eq!(std::fs::read(&victim).unwrap(), b"innocent");
        }
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_bare_name_gets_the_native_extension() {
    let d = dir("bare");
    let mut s = session();
    s.execute("file.saveAs", &json!({"path": p(&d.join("design"))})).unwrap();
    assert!(d.join("design.lfig").is_file());
    assert!(!d.join("design").exists());
    let mut s = session();
    s.execute("file.save", &json!({"path": p(&d.join("other"))})).unwrap();
    assert!(d.join("other.lfig").is_file());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn an_existing_foreign_native_file_is_refused_without_overwrite() {
    let d = dir("foreign-native");
    let target = d.join("taken.lfig");
    std::fs::write(&target, b"someone else's").unwrap();
    for cmd in ["file.save", "file.saveAs"] {
        let mut s = session();
        assert!(s.execute(cmd, &json!({"path": p(&target)})).is_err(), "{cmd}");
        assert!(s.execute(cmd, &json!({"path": p(&target), "overwrite": false})).is_err(), "{cmd} overwrite:false");
        assert_eq!(std::fs::read(&target).unwrap(), b"someone else's");
    }
    let mut s = session();
    s.execute("file.saveAs", &json!({"path": p(&target), "overwrite": true})).unwrap();
    assert_ne!(std::fs::read(&target).unwrap(), b"someone else's");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_legacy_figcraft_file_still_saves_in_place() {
    let d = dir("legacy");
    let path = p(&d.join("old.figcraft"));
    let mut s = session();
    s.execute("file.save", &json!({"path": path})).unwrap();
    s.execute("shape.rectangle", &json!({"width": 20, "height": 20})).unwrap();
    s.execute("file.save", &json!({})).unwrap();
    s.execute("file.save", &json!({"path": path})).unwrap();
    assert!(!s.ds().unwrap().is_dirty());
    let (doc, _) = super::load::load(&path).unwrap();
    assert_eq!(doc.nodes().filter(|n| !n.is_page()).count(), 2);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_confined_save_over_an_existing_file_outside_the_roots_says_only_that_it_is_outside() {
    use crate::file_access::{Roots, confined};
    let d = dir("confined");
    std::fs::create_dir_all(d.join("out")).unwrap();
    let outside = d.join("taken.lfig");
    std::fs::write(&outside, b"someone else's").unwrap();
    let out = p(&d.join("out"));
    let roots = std::sync::Arc::new(Roots::new(std::slice::from_ref(&out), std::slice::from_ref(&out)).unwrap());
    let mut s = session();
    let e = confined(Some(&roots), || s.execute("file.saveAs", &json!({"path": p(&outside)}))).unwrap_err().to_string();
    assert!(e.contains("automation path rejected"), "{e}");
    assert_eq!(std::fs::read(&outside).unwrap(), b"someone else's");
    let _ = std::fs::remove_dir_all(&d);
}
