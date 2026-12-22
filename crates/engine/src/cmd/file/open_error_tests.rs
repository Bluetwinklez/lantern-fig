//! A file that will not open is named for what it is: a picture, an SVG, a `.fig` design file or a
//! Lantern Fig document, not always "a Lantern Fig file", and without the decoder's raw bytes.

use super::load::{load_bytes, plain_open_error};
use crate::EngineError;

fn said(bytes: &[u8], name: &str) -> String {
    load_bytes(bytes, name).err().unwrap_or_else(|| panic!("{name} should not open")).to_string()
}

#[test]
fn an_empty_file_is_called_empty_whatever_its_type() {
    for name in ["a.png", "a.svg", "a.fig", "a.lfig", "dir/a.figcraft"] {
        let m = said(&[], name);
        assert!(m.contains("is empty"), "{name}: {m}");
        assert!(!m.contains("not a valid Lantern Fig file"), "{name}: {m}");
    }
}

#[test]
fn a_damaged_picture_is_not_a_damaged_lantern_fig_file_and_shows_no_raw_bytes() {
    let bytes: Vec<u8> = [&[0x89, b'P', b'N', b'G', 13, 10, 26, 10][..], &(0u8..=255).collect::<Vec<_>>()].concat();
    let m = said(&bytes, "photo.png");
    assert!(m.starts_with("photo.png is not a readable PNG picture"), "{m}");
    assert!(!m.contains("u{") && !m.contains("Lantern Fig file"), "{m}");
}

#[test]
fn a_damaged_svg_or_fig_or_lfig_names_its_own_kind() {
    assert!(said(b"<svg", "a.svg").starts_with("a.svg is not a readable SVG drawing"));
    assert!(said(&[7u8; 300], "a.fig").starts_with("a.fig is not a readable .fig design file"));
    assert!(said(&[7u8; 300], "a.lfig").starts_with("a.lfig can't be opened"));
}

#[test]
fn errors_that_read_well_pass_through() {
    let kept = plain_open_error(EngineError::Other("this image can't be read: the file is damaged or too large".into()), "a.png");
    assert_eq!(kept.to_string(), "this image can't be read: the file is damaged or too large");
    let size = plain_open_error(EngineError::Other("not a valid Lantern Fig file: document.json is too large".into()), "a.lfig");
    assert!(size.to_string().starts_with("a.lfig can't be opened: its document part"), "{size}");
}
