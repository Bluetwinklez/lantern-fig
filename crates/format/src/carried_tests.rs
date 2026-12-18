// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! What a file holds past what is loaded (versions and branches past their count or budget, a
//! library that can't be read) stays in it, byte for byte, when it is saved again.

use std::io::{Read, Write};
use std::sync::Arc;

use lantern_fig_doc::Document;

use super::*;

fn doc_json(name: &str) -> Vec<u8> {
    serde_json::to_vec(&to_json(&Document::new(name)).unwrap()).unwrap()
}

fn zip_of(members: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut z = zip::ZipWriter::new(&mut buf);
    for (name, bytes) in members {
        z.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(bytes).unwrap();
    }
    z.finish().unwrap();
    buf.into_inner()
}

/// The version index of [`with_versions`].
fn index_of(n: usize) -> Vec<u8> {
    let entries: Vec<serde_json::Value> = (0..n).map(|i| serde_json::json!({"id": format!("v{i}"), "name": format!("V{i}"), "time": i})).collect();
    serde_json::to_vec(&serde_json::json!({ "versions": entries })).unwrap()
}

/// A file with `n` versions, each snapshot different.
fn with_versions(n: usize) -> Vec<u8> {
    let mut members = vec![("document.json".to_string(), doc_json("Current")), ("versions/index.json".to_string(), index_of(n))];
    members.extend((0..n).map(|i| (format!("versions/v{i}.json"), doc_json(&format!("Snap {i}")))));
    zip_of(&members)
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

fn has(bytes: &[u8], name: &str) -> bool {
    zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap().by_name_raw(name.as_bytes()).is_ok()
}

fn listed_versions(bytes: &[u8], dir: &str) -> Vec<String> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut text = Vec::new();
    z.by_name(&format!("{dir}/index.json")).unwrap().read_to_end(&mut text).unwrap();
    lantern_lantern_fig_format::read_version_index(&text).unwrap().versions.into_iter().map(|e| e.id).collect()
}

#[test]
fn versions_past_the_count_stay_in_the_file_byte_for_byte() {
    let n = MAX_VERSIONS + 2;
    let original = with_versions(n);
    let loaded = load_bytes_with_versions(&original).unwrap();
    assert_eq!(loaded.versions.len(), MAX_VERSIONS);
    assert_eq!(loaded.carried.version_count(), 2);
    assert!(loaded.issues.iter().any(|i| i.contains("stay in the file")), "{:?}", loaded.issues);

    let saved = save_bytes_carrying(&loaded.doc, None, &loaded.versions, &loaded.branches, &loaded.carried).unwrap();
    for i in MAX_VERSIONS..n {
        let name = format!("versions/v{i}.json");
        assert_eq!(raw(&saved, &name), raw(&original, &name), "{name}");
    }
    // Every version is listed, the loaded ones first, so the same ones load again.
    let ids: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
    assert_eq!(listed_versions(&saved, "versions"), ids);
    let again = load_bytes_with_versions(&saved).unwrap();
    assert_eq!(again.versions.iter().map(|v| v.id.clone()).collect::<Vec<_>>(), ids[..MAX_VERSIONS]);
    assert_eq!(again.carried.version_count(), 2);

    // A save without them is what deleted them.
    let lossy = save_bytes_with_history(&loaded.doc, None, &loaded.versions, &loaded.branches).unwrap();
    assert!(!has(&lossy, &format!("versions/v{}.json", n - 1)));
}

#[test]
fn versions_past_the_bytes_budgets_stay_in_the_file() {
    let original = with_versions(2);
    // The history's own budget: nothing fits, so both versions are carried.
    let limits = lantern_lantern_fig_format::ArchiveLimits { max_entries: u64::MAX, max_total_bytes: u64::MAX };
    let mut z = lantern_lantern_fig_format::Archive::open(&original, limits).unwrap();
    let mut raw_zip = zip::ZipArchive::new(std::io::Cursor::new(original.as_slice())).ok();
    let (mut issues, mut budget, mut unpacked, mut carried) = (Vec::new(), 0, Unpacked::new(MAX_UNPACKED), Carried::default());
    let kept = read_versions(&mut z, raw_zip.as_mut(), "versions", &BTreeMap::new(), &mut issues, &mut budget, &mut unpacked, &mut carried, None);
    assert!(kept.is_empty());
    assert_eq!(carried.version_count(), 2, "{issues:?}");
    let saved = save_bytes_carrying(&Document::new("Current"), None, &kept, &[], &carried).unwrap();
    for name in ["versions/v0.json", "versions/v1.json"] {
        assert_eq!(raw(&saved, name), raw(&original, name), "{name}");
    }
    assert_eq!(listed_versions(&saved, "versions"), ["v0", "v1"]);

    // The archive-wide unpack limit: room for the document and the index only.
    let unpacked_room = (doc_json("Current").len() + index_of(2).len()) as u64;
    let loaded = load_limited(&original, IMAGE_BUDGET, unpacked_room).unwrap();
    assert!(loaded.versions.is_empty() && loaded.carried.version_count() == 2, "{:?}", loaded.issues);
    let saved = save_bytes_carrying(&loaded.doc, None, &loaded.versions, &loaded.branches, &loaded.carried).unwrap();
    assert_eq!(raw(&saved, "versions/v1.json"), raw(&original, "versions/v1.json"));
}

#[test]
fn a_new_version_is_listed_before_the_carried_ones_and_ids_never_clash() {
    let original = with_versions(MAX_VERSIONS + 1);
    let mut loaded = load_bytes_with_versions(&original).unwrap();
    let last = format!("v{MAX_VERSIONS}");
    assert!(loaded.carried.has_version_id(&last));
    loaded.versions.remove(0);
    loaded.versions.push(Version::new("new", "New", "", 9, Arc::new(Document::new("New"))));
    let saved = save_bytes_carrying(&loaded.doc, None, &loaded.versions, &[], &loaded.carried).unwrap();
    let listed = listed_versions(&saved, "versions");
    assert_eq!(listed[MAX_VERSIONS - 1..], ["new".to_string(), last.clone()]);
    assert!(!has(&saved, "versions/v0.json"), "a version deleted in the app is gone");
    // A version made with a carried version's id is refused rather than written twice.
    loaded.versions.push(Version::new(last, "Clash", "", 10, Arc::new(Document::new("Clash"))));
    assert!(save_bytes_carrying(&loaded.doc, None, &loaded.versions, &[], &loaded.carried).is_err());
}

fn branch(id: &str, doc: &Document) -> Branch {
    Branch {
        id: id.into(),
        name: format!("Branch {id}"),
        time: 1,
        client: 2,
        state: BranchState::Active,
        base: Arc::new(doc.clone()),
        head: Arc::new(Document::new(format!("Head {id}"))),
        versions: vec![Version::new("bv", "On the branch", "", 3, Arc::new(Document::new(format!("Branch version {id}"))))],
    }
}

#[test]
fn branches_past_the_count_stay_in_the_file_byte_for_byte() {
    let doc = Document::new("Main");
    let branches: Vec<Branch> = (0..=MAX_BRANCHES).map(|i| branch(&format!("b{i}"), &doc)).collect();
    let original = save_bytes_with_history(&doc, None, &[], &branches).unwrap();
    let loaded = load_bytes_with_versions(&original).unwrap();
    assert_eq!(loaded.branches.len(), MAX_BRANCHES);
    assert_eq!(loaded.carried.branch_count(), 1);
    let saved = save_bytes_carrying(&loaded.doc, None, &[], &loaded.branches, &loaded.carried).unwrap();
    let last = format!("branches/b{MAX_BRANCHES}");
    for part in ["base.json", "head.json", "versions/index.json", "versions/bv.json"] {
        let name = format!("{last}/{part}");
        assert_eq!(raw(&saved, &name), raw(&original, &name), "{name}");
    }
    let again = load_bytes_with_versions(&saved).unwrap();
    assert_eq!(again.branches.len(), MAX_BRANCHES);
    assert!(again.carried.has_branch_id(&format!("b{MAX_BRANCHES}")));
}

#[test]
fn a_library_that_cannot_be_read_stays_in_the_file_until_a_new_one_is_published() {
    let original = zip_of(&[
        ("document.json".to_string(), doc_json("Kit")),
        ("library/manifest.json".to_string(), b"{nope".to_vec()),
        ("library/document.json".to_string(), doc_json("Published")),
    ]);
    let loaded = load_bytes_with_versions(&original).unwrap();
    assert!(loaded.doc.published.is_none());
    assert!(loaded.issues.iter().any(|i| i.contains("library") && i.contains("stays in the file")), "{:?}", loaded.issues);
    let saved = save_bytes_carrying(&loaded.doc, None, &[], &[], &loaded.carried).unwrap();
    for name in ["library/manifest.json", "library/document.json"] {
        assert_eq!(raw(&saved, name), raw(&original, name), "{name}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_file_saved_in_place_keeps_what_was_left_out_and_refuses_when_it_changed() {
    let n = MAX_VERSIONS + 1;
    let original = with_versions(n);
    // The legacy extension reads and writes the same way.
    let path = std::env::temp_dir().join(format!("lantern-fig-carried-{}.{LEGACY_EXTENSION}", std::process::id()));
    std::fs::write(&path, &original).unwrap();
    let loaded = load_file_with_versions(&path).unwrap();
    assert_eq!(loaded.carried.version_count(), 1);
    let name = format!("versions/v{MAX_VERSIONS}.json");
    for _ in 0..2 {
        save_file_carrying(&loaded.doc, &path, None, &loaded.versions, &loaded.branches, &loaded.carried, &[], false, || Ok(())).unwrap();
        assert_eq!(raw(&std::fs::read(&path).unwrap(), &name), raw(&original, &name));
    }
    // Replaced by a file without it: the save is refused and the file left as it is.
    let other = save_bytes(&Document::new("Other"), None).unwrap();
    std::fs::write(&path, &other).unwrap();
    let err = save_file_carrying(&loaded.doc, &path, None, &loaded.versions, &loaded.branches, &loaded.carried, &[], false, || Ok(())).unwrap_err();
    assert!(err.to_string().contains("couldn't be copied"), "{err}");
    assert_eq!(std::fs::read(&path).unwrap(), other);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_version_measures_what_the_history_keeps() {
    let doc = Arc::new(Document::new("Measured"));
    let made = Version::new("m", "M", "", 0, doc.clone());
    let size = made.stored_bytes().unwrap();
    assert!(size > 0 && size < MAX_VERSION_BYTES);
    // What it takes once saved and read back is within the measure.
    let loaded = load_bytes_with_versions(&save_bytes_with_versions(&Document::new("Main"), None, &[made]).unwrap()).unwrap();
    let read = loaded.versions[0].stored_bytes().unwrap();
    assert!(read <= size, "{read} > {size}");
}
