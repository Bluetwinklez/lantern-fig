// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Versions a file holds past what Lantern Fig loads stay in it when the app saves it, and the
//! history the app adds to never passes the bytes a file's history keeps when it opens.

// The browser build writes no files.
#![cfg(not(target_arch = "wasm32"))]

use std::io::Read;

use super::*;

fn file(name: &str, ext: &str) -> String {
    let d = std::env::temp_dir().join(format!("lantern-fig-engine-carried-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(format!("design.{ext}")).to_string_lossy().into_owned()
}

/// A file with `n` versions, each snapshot different.
fn file_with_versions(n: usize) -> Vec<u8> {
    let doc = lantern_fig_doc::Document::new("Design");
    let versions: Vec<Version> = (0..n)
        .map(|i| Version::new(format!("v{i}"), &format!("V{i}"), "", i as u64, Arc::new(lantern_fig_doc::Document::new(format!("Snap {i}")))))
        .collect();
    lantern_fig_format::save_bytes_with_versions(&doc, None, &versions).unwrap()
}

/// Member `name` of archive `bytes` as stored (compressed), with its checksum.
fn raw(bytes: &[u8], name: &str) -> (u32, Vec<u8>) {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut f = z.by_name_raw(name.as_bytes()).unwrap_or_else(|e| panic!("{name}: {e}"));
    let crc = f.crc32();
    let mut out = Vec::new();
    f.read_to_end(&mut out).unwrap();
    (crc, out)
}

#[test]
fn versions_past_the_count_survive_saves_byte_for_byte() {
    let n = lantern_fig_format::MAX_VERSIONS + 2;
    let original = file_with_versions(n);
    let skipped: Vec<String> = (lantern_fig_format::MAX_VERSIONS..n).map(|i| format!("versions/v{i}.json")).collect();
    // The legacy extension opens and saves in place like `.lfig`.
    for ext in [lantern_fig_format::LEGACY_EXTENSION, lantern_fig_format::EXTENSION] {
        let path = file(&format!("count-{ext}"), ext);
        std::fs::write(&path, &original).unwrap();
        let mut s = Session::new();
        s.execute("file.open", &json!({"path": path})).unwrap();
        assert_eq!(s.ds().unwrap().versions.len(), lantern_fig_format::MAX_VERSIONS);
        assert!(!s.ds().unwrap().carried.is_empty(), "the versions past the count are carried");

        // In place, twice (the second copies from what the first wrote), and as a download.
        s.execute("shape.rectangle", &json!({"width": 10, "height": 10})).unwrap();
        s.execute("file.save", &json!({})).unwrap();
        s.execute("shape.rectangle", &json!({"width": 20, "height": 20})).unwrap();
        s.execute("file.save", &json!({})).unwrap();
        let saved = std::fs::read(&path).unwrap();
        let download = file_bytes(s.ds().unwrap()).unwrap();
        for name in &skipped {
            assert_eq!(raw(&saved, name), raw(&original, name), "{name} is unchanged in the saved file");
            assert_eq!(raw(&download, name), raw(&original, name), "{name} is unchanged in the download");
        }
        // The file still lists every version, the loaded ones first.
        let reopened = lantern_fig_format::load_file_with_versions(std::path::Path::new(&path)).unwrap();
        assert_eq!(reopened.versions.len(), lantern_fig_format::MAX_VERSIONS);
        assert_eq!(reopened.carried.version_count(), n - lantern_fig_format::MAX_VERSIONS);
        assert!(reopened.issues.iter().any(|i| i.contains("stay in the file")), "{:?}", reopened.issues);

        // Saved as another file, they go along too.
        let copy = file(&format!("count-copy-{ext}"), lantern_fig_format::EXTENSION);
        let _ = std::fs::remove_file(&copy);
        s.execute("file.saveAs", &json!({"path": copy})).unwrap();
        let copied = std::fs::read(&copy).unwrap();
        for name in &skipped {
            assert_eq!(raw(&copied, name), raw(&original, name), "{name} is unchanged in the copy");
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&copy);
    }
}

#[test]
fn a_save_that_cannot_copy_what_was_left_out_is_refused() {
    let path = file("changed", lantern_fig_format::EXTENSION);
    std::fs::write(&path, file_with_versions(lantern_fig_format::MAX_VERSIONS + 1)).unwrap();
    let mut s = Session::new();
    s.execute("file.open", &json!({"path": path})).unwrap();
    // Another app replaces the file with one that doesn't hold the left-out version: saving the
    // tab, even to another file, can't copy it, so nothing is written.
    let other = file("changed-other", lantern_fig_format::EXTENSION);
    let _ = std::fs::remove_file(&other);
    std::fs::write(&path, lantern_fig_format::save_bytes(&lantern_fig_doc::Document::new("Other"), None).unwrap()).unwrap();
    let err = s.execute("file.saveAs", &json!({"path": other})).unwrap_err().to_string();
    assert!(err.contains("couldn't be copied"), "{err}");
    assert!(!std::path::Path::new(&other).exists(), "nothing was written");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_version_past_the_history_bytes_is_refused_and_autosaves_make_room() {
    let mut s = Session::new();
    s.execute("shape.rectangle", &json!({"width": 10, "height": 10})).unwrap();
    let ds = s.ds_mut().unwrap();
    // Far too small a history: the version doesn't fit and nothing changes.
    let err = super::version::add_version_within(ds, "Big", "", false, 1).unwrap_err().to_string();
    assert!(err.contains("wasn't added"), "{err}");
    assert!(ds.versions.is_empty());

    // Room for one version: an autosave makes room for a named version, which then fills it.
    super::version::add_version_within(ds, "Auto", "", true, u64::MAX).unwrap().unwrap();
    let one = ds.versions[0].stored_bytes().unwrap();
    assert!(one > 0);
    super::version::add_version_within(ds, "Named", "", false, one + one / 2).unwrap().unwrap();
    assert_eq!(ds.versions.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["Named"]);
    assert!(super::version::add_version_within(ds, "Another", "", false, one + one / 2).is_err(), "the named version is never dropped");
    assert_eq!(ds.versions.len(), 1);
}
