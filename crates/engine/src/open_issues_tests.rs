// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Opening a native file that lost something (a damaged image): the session says so, with the
//! reason, and the file still opens.

use lantern_fig_doc::Document;
use serde_json::json;

use crate::Session;

/// A 1×1 PNG.
const PNG: [u8; 67] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
    0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0x00, 0x00, 0x02,
    0x00, 0x00, 0x01, 0xe2, 0x21, 0xbc, 0x33, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn file(name: &str, damage: bool) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lantern-fig-open-issues-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut d = Document::new("Pics");
    lantern_fig_format::add_image(&mut d, PNG.to_vec()).unwrap();
    let mut bytes = lantern_fig_format::save_bytes(&d, None).unwrap();
    if damage {
        // Images are stored as they are: change one byte of the PNG, not its checksum.
        let at = bytes.windows(PNG.len()).position(|w| w == PNG).unwrap();
        bytes[at + 30] ^= 0xff;
    }
    let path = dir.join("pics.figcraft");
    std::fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn a_file_with_a_damaged_image_opens_and_says_what_was_lost() {
    let path = file("damaged", true);
    let mut s = Session::new();
    let r = s.execute("file.open", &json!({"path": path.to_string_lossy()})).unwrap();
    assert!(r["repairs"].as_array().is_some_and(|a| a.len() == 1), "{r}");
    let m = s.message.take().expect("the session says so");
    assert!(m.starts_with("pics: image ") && m.contains("couldn't be read") && m.contains("drops it"), "{m}");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn repaired_doc_refuses_silent_in_place_save() {
    use crate::cmd::file::{FileSnapshot, PreparedNativeSave};

    let path = file("repair-save", true);
    let original = std::fs::read(&path).unwrap();
    let mut s = Session::new();
    s.prefs.auto_save = true;
    let open = json!({"path": path.to_string_lossy()});
    s.execute("file.open", &open).unwrap();
    s.execute("file.revert", &json!({})).unwrap();
    s.execute("shape.rectangle", &json!({"width": 10, "height": 10})).unwrap();
    let uid = s.ds().unwrap().uid;
    assert!(s.ds().unwrap().has_repaired_file());
    assert!(PreparedNativeSave::prepare_auto(&mut s, uid).unwrap().is_none());
    assert!(PreparedNativeSave::prepare(&mut s, &json!({})).is_err());
    assert!(PreparedNativeSave::prepare_as(&mut s, &path.to_string_lossy(), false).is_err());
    let snapshot = FileSnapshot::of(s.ds().unwrap());
    let bytes = snapshot.encode().unwrap();
    assert!(snapshot.save(&mut s, &bytes).is_err());
    let err = s.execute("file.save", &json!({})).unwrap_err().to_string();
    assert!(err.contains("confirmRepair"), "{err}");
    assert!(s.execute("file.saveAs", &json!({"path": path.to_string_lossy(), "overwrite": true})).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(s.ds().unwrap().is_dirty());

    let confirmed = PreparedNativeSave::prepare(&mut s, &json!({"confirmRepair": true})).unwrap().unwrap();
    confirmed.write().unwrap().commit(&mut s);
    assert_ne!(std::fs::read(&path).unwrap(), original);
    assert!(!s.ds().unwrap().has_repaired_file());
    s.execute("shape.rectangle", &json!({"width": 20, "height": 20})).unwrap();
    assert!(PreparedNativeSave::prepare_auto(&mut s, uid).unwrap().is_some());
    s.execute("file.save", &json!({})).unwrap();
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn an_intact_file_opens_without_a_message() {
    let path = file("intact", false);
    let mut s = Session::new();
    let r = s.execute("file.open", &json!({"path": path.to_string_lossy()})).unwrap();
    assert!(r["repairs"].as_array().is_some_and(Vec::is_empty), "{r}");
    assert!(s.message.is_none());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn file_close_rejects_a_bad_index_instead_of_closing_another_document() {
    let mut s = Session::new();
    s.execute("file.new", &json!({})).unwrap();
    s.execute("file.new", &json!({})).unwrap();
    let docs = s.docs.len();
    for index in [json!(-1), json!(1.5), json!(99)] {
        let r = s.execute("file.close", &json!({"index": index, "force": true}));
        assert!(r.is_err(), "index {index} must be rejected, got {r:?}");
        assert_eq!(s.docs.len(), docs, "index {index} closed a document");
    }
}
