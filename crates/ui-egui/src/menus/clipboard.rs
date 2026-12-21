// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use serde_json::Value;

use super::{FigApp, dev_mode_refuses, json, trn};
use crate::i18n::trf;

/// Run a menu item: some open dialogs or use platform services, the rest go to the engine.
/// Paste: the system clipboard wins when it holds something newer than our own copy (layers copied
/// from another design app, an image, SVG or text from another app); otherwise our copied layers.
/// `event_text` is the text the platform handed over with the paste event (the browser has no
/// other way to read it; the desktop's clipboard bridge has already read it). `at`: the page
/// point to paste at (Paste here); `None` pastes in the middle of the view.
/// In Dev Mode only a comment's link pastes (it opens the thread); everything else would edit.
pub fn paste(app: &mut FigApp, event_text: Option<&str>, at: Option<(f64, f64)>) {
    // A gesture injected through the control channel pastes only our own copied layers: it must not
    // read (and so expose) the user's system clipboard.
    if app.control_synthetic {
        // Synthetic input is user-like: Dev Mode refuses the paste here too, and only the engine's
        // own copied layers are pasted (the system clipboard is never read).
        if !(at.is_none() && crate::property_rows::paste(app)) && !dev_mode_refuses(app, "edit.paste") {
            app.run("edit.paste", at.map_or(json!({}), |(x, y)| json!({"x": x, "y": y})));
        }
        return;
    }
    // Only HTML that holds readable design data takes this path; other HTML pastes as before.
    if let Some(html) = app.services.clipboard_get_html().filter(|h| lantern_fig_engine::cmd::edit::design_clipboard_buffer(h).is_some()) {
        if dev_mode_refuses(app, "edit.paste") {
            return;
        }
        let mut params = json!({"html": html});
        if let Some((x, y)) = at {
            params["x"] = json!(x);
            params["y"] = json!(y);
        }
        // A paste the user made: what was left out shows in the import report.
        if let Some(r) = app.run_user("edit.pasteDesignLayers", params) {
            // The pasted layers are now our copy: text another app puts on the clipboard later is newer.
            app.ui.last_copy = Some(app.services.clipboard_get_text().unwrap_or_default());
            app.ui.last_copy_generation = app.session.clipboard.layers_generation;
            let missing: Vec<&str> = r["missingImages"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            let left_out = r["warnings"].as_array().map_or(0, Vec::len);
            if !missing.is_empty() {
                // Name the layers: an image the clipboard didn't carry is easy to miss among them.
                app.toast(trf("Pasted design layers; the clipboard didn't carry the images of: {layers}", &[("layers", &missing.join(", "))]));
            } else if left_out > 0 {
                app.toast(trn("Pasted design layers; {n} kinds of content were left out", left_out, &[]));
            }
        }
        return;
    }
    // The text the platform handed over with the paste event is the system clipboard's text: the
    // browser delivers it, and the desktop's async clipboard bridge read it while the window
    // thread was free to serve the transfer. Never re-read the clipboard synchronously for it —
    // on the desktop that read blocks the window thread for the read timeout, and when this app
    // itself owns the clipboard (a self-paste) its own source can only be served by that very
    // thread, so the read waits the full timeout and the window freezes for seconds (#2021).
    // A paste the platform didn't hand text over (a chord, an image, the menu) reads it, as before.
    let sys_text =
        if let Some(t) = event_text { (!t.is_empty()).then(|| t.to_string()) } else { app.services.clipboard_get_text().filter(|t| !t.is_empty()) };
    // The text matching `last_copy` means the system clipboard still holds what we mirrored only
    // while the engine clipboard is the one we mirrored. A control-channel copy changes the engine
    // clipboard without writing the system clipboard, so its generation no longer matches and the
    // user's own text is pasted instead of the programmatic selection.
    let ours = sys_text.as_deref().is_some_and(|t| our_copy(app, t));
    let (cx, cy) = at.or_else(|| app.session.ds().ok().map(|d| (d.view.cx, d.view.cy))).unwrap_or((0.0, 0.0));
    let file = app.services.clipboard_image_file();
    if file.is_some() || !ours {
        // Finder also offers a filename and a TIFF icon. A copied image file supplies its own
        // pixels; a read error must not turn it into a successful paste of the icon.
        let source = match file {
            Some(path) => Some(ImageSource::File(path)),
            None => clipboard_image(app),
        };
        if let Some(source) = source
            && let Some(paste) = ImagePaste::new(app, at, (cx, cy), sys_text.clone())
        {
            return start_image(app, paste, source);
        }
    }
    paste_other(app, sys_text, !ours, at, (cx, cy));
}

/// Paste what isn't an image: `text` when it is `newer` than our copy, else our copy.
fn paste_other(app: &mut FigApp, text: Option<String>, newer: bool, at: Option<(f64, f64)>, (cx, cy): (f64, f64)) {
    if newer {
        // Not ours: any other text is newer (another app's text, SVG, a comment link) and wins.
        // Our own marker for copied layers without a text/SVG mirror is never a text paste; when
        // the engine copy moved on it falls through to `edit.paste` (the only layers we still have).
        if let Some(text) = text.filter(|t| !is_clipboard_marker(t)) {
            return paste_text(app, &text, (cx, cy), at.is_none());
        }
    }
    // Nothing newer from another app: a fill, stroke or effect copied from its row, when that was
    // the last copy, else our copied layers.
    if at.is_none() && crate::property_rows::paste(app) {
        return;
    }
    if !dev_mode_refuses(app, "edit.paste") {
        app.run("edit.paste", at.map_or(json!({}), |(x, y)| json!({"x": x, "y": y})));
    }
}

/// Whether `text` is what we mirrored to the system clipboard for the engine's current copy.
fn our_copy(app: &FigApp, text: &str) -> bool {
    if app.ui.last_copy_generation != app.session.clipboard.layers_generation {
        return false;
    }
    let Some(last) = app.ui.last_copy.as_deref() else { return false };
    // Some clipboard bridges return only the beginning of a large copied SVG. That prefix still
    // belongs to the copy whose layers are intact in the engine clipboard; importing it as SVG
    // fails with an unexpected end of stream. Require enough content to distinguish a truncated
    // SVG from a generic clipboard value that happens to share a short prefix.
    text == last || (text.len() >= 256 && last.starts_with(text) && lantern_fig_engine::looks_like_svg(text))
}

/// Paste to replace: SVG another app put on the system clipboard replaces the selection (#2967);
/// otherwise our copied layers do. The control channel never reads the system clipboard. No paste
/// event brings the text, so it's read without holding up the window ([`Services::clipboard_read_text`])
/// and the replace runs once it's there, in the file it was asked in, on the layers selected when
/// it was asked. A read that fails replaces nothing: our copy may be older than what the user
/// meant to paste.
///
/// [`Services::clipboard_read_text`]: crate::Services::clipboard_read_text
pub fn paste_replace(app: &mut FigApp) {
    if app.control_synthetic {
        app.run("edit.pasteReplace", json!({}));
        return;
    }
    use crate::services::Picked;
    let ids = app.session.selection().to_vec();
    app.start_pick(
        |services| -> crate::services::PickFuture {
            let read = services.clipboard_read_text();
            // Always picked: a clipboard with no text still replaces with our copied layers.
            Box::pin(async move {
                Some(read.await.map_or_else(
                    |()| Picked::Unreadable(crate::i18n::tr("Couldn't read the clipboard, so nothing was replaced.").to_string()),
                    |text| Picked::Contents(String::new(), text.unwrap_or_default().into_bytes()),
                ))
            })
        },
        true,
        move |app, picked| {
            let text = match picked {
                Picked::Contents(_, text) => text,
                Picked::Unreadable(why) => return app.toast(why),
                Picked::Path(_) => return,
            };
            let svg = String::from_utf8(text).ok().filter(|t| !our_copy(app, t) && lantern_fig_engine::looks_like_svg(t));
            let mut params = json!({"ids": ids});
            if let Some(svg) = svg {
                params["svg"] = json!(svg);
            }
            app.run("edit.pasteReplace", params);
        },
    );
}

/// The marker Lantern Fig puts on the system clipboard for copied layers with no text/SVG mirror.
fn is_clipboard_marker(text: &str) -> bool {
    text.starts_with("lantern-fig://clipboard/")
}

/// Paste text from another app at `(cx, cy)` (`center`: centred there): a comment's link opens its
/// thread, a prototype's link presents it, SVG imports, spreadsheet cells on a board make a table,
/// a web address on a board makes a link card, anything else becomes a text layer.
fn paste_text(app: &mut FigApp, text: &str, (cx, cy): (f64, f64), center: bool) {
    let board = app.session.doc().is_ok_and(lantern_fig_engine::board::is_board);
    if text.trim().starts_with("lantern-fig://comment/") {
        app.run("comment.open", json!({"link": text.trim()}));
    } else if text.trim().starts_with(lantern_fig_engine::cmd::proto::PRESENT_LINK) {
        app.run("proto.present", json!({"link": text.trim()}));
    } else if dev_mode_refuses(app, "edit.paste") {
        // Dev Mode: the note says why nothing was pasted.
    } else if let Some((cells, more)) = board.then(|| lantern_fig_engine::board_table::spreadsheet_cells(text)).flatten() {
        // Centred in the view, or (Paste here) its top-left at the point.
        let mut params = json!({"cells": cells});
        if !center {
            (params["x"], params["y"]) = (json!(cx), json!(cy));
        }
        if app.run("board.table", params).is_some() && more {
            let (rows, columns) = (lantern_fig_engine::board_table::MAX_ROWS, lantern_fig_engine::board_table::MAX_COLUMNS);
            app.toast(trf(
                "A table takes at most {rows} rows and {columns} columns: the rest wasn't pasted",
                &[("rows", &rows.to_string()), ("columns", &columns.to_string())],
            ));
        }
    } else if let Some(url) = board.then(|| lantern_fig_engine::board::web_address(text)).flatten() {
        // A card at once (centred in the view, or its top-left at the point), its preview when the
        // page answers: offline it stays a card naming the address and site.
        let mut params = json!({"url": url});
        if !center {
            (params["x"], params["y"]) = (json!(cx), json!(cy));
        }
        if let Some(card) = app.run("board.link", params) {
            let started = app.session.start_background("board.linkPreview", json!({"id": card["id"]}));
            if let Err(e) = started {
                app.failed("board.linkPreview", &e);
            }
        }
    } else if lantern_fig_engine::looks_like_svg(text) {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        app.run_user("file.import", json!({"data": b64, "name": "Pasted SVG.svg", "x": cx, "y": cy, "center": center}));
    } else {
        app.run("text.create", json!({"text": text, "x": cx, "y": cy}));
    }
}

/// An image to paste, not decoded yet.
enum ImageSource {
    /// A copied image file.
    File(std::path::PathBuf),
    /// The clipboard's own PNG.
    Png(Vec<u8>),
    /// The clipboard's decoded pixels (RGBA).
    Pixels(u32, u32, Vec<u8>),
}

/// Why an image didn't paste: what to say, or nothing when something else on the clipboard may.
type Unpasted = Option<String>;

impl ImageSource {
    /// The encoded image, proven to decode, and its size in pixels.
    fn decode(self) -> Result<(Vec<u8>, (u32, u32)), Unpasted> {
        match self {
            Self::File(path) => lantern_fig_engine::file_access::read_capped(&path, lantern_fig_doc::ImageData::MAX_BYTES)
                .map_err(|e| Some(e.to_string()))
                .and_then(|bytes| with_pixel_size(bytes).ok_or_else(|| Some(crate::unreadable(&path.to_string_lossy())))),
            Self::Png(png) => with_pixel_size(png).ok_or(None),
            Self::Pixels(w, h, rgba) => encoded(w, h, rgba).and_then(with_pixel_size).ok_or(None),
        }
    }
}

/// The clipboard's image: its own PNG, else its decoded pixels.
fn clipboard_image(app: &mut FigApp) -> Option<ImageSource> {
    let png = app.services.clipboard_get_png().filter(|png| png.len() <= crate::MAX_CLIPBOARD_PNG_BYTES);
    png.map(ImageSource::Png).or_else(|| clipboard_pixels(app))
}

fn clipboard_pixels(app: &mut FigApp) -> Option<ImageSource> {
    app.services.clipboard_get_image().map(|(w, h, rgba)| ImageSource::Pixels(w, h, rgba))
}

/// Where a pasted image goes, settled when it was pasted: it is read meanwhile.
struct ImagePaste {
    at: Option<(f64, f64)>,
    centre: (f64, f64),
    /// The clipboard's text, pasted instead when the image can't be read.
    text: Option<String>,
    target: crate::pending_open::ImportTarget,
    /// The one selected layer that takes the image as its top fill.
    fill: Option<lantern_fig_doc::NodeId>,
    #[cfg(not(target_arch = "wasm32"))]
    destination: lantern_fig_engine::cmd::file::ImportDestination,
}

/// A pasted image ready to place: `file.import`'s parameters and, when it was prepared away from
/// the UI thread, the edit itself.
struct ReadImage {
    params: Value,
    #[cfg(not(target_arch = "wasm32"))]
    edit: Option<lantern_fig_engine::cmd::file::ImportedEdit>,
}

/// An image being read for a paste, on a worker.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct PasteJob {
    result: std::sync::mpsc::Receiver<Result<ReadImage, Unpasted>>,
    paste: ImagePaste,
    png: bool,
}

impl ImagePaste {
    /// `None` without a document to paste into.
    fn new(app: &FigApp, at: Option<(f64, f64)>, centre: (f64, f64), text: Option<String>) -> Option<Self> {
        let ds = app.session.ds().ok()?;
        let fill = match app.session.selection()[..] {
            [layer] if at.is_none() && takes_fill(&ds.doc, layer) => Some(layer),
            _ => None,
        };
        Some(Self {
            at,
            centre,
            text,
            target: crate::pending_open::ImportTarget { uid: ds.uid, page: ds.page, name: ds.doc.name.clone() },
            fill,
            #[cfg(not(target_arch = "wasm32"))]
            destination: lantern_fig_engine::cmd::file::ImportDestination::new(ds, ds.page),
        })
    }

    /// What reads `source`, free of the app: decoded and placed on a copy of the document. (A fill
    /// is decoded the same way: the renderer keeps the pixels for the edit that follows.)
    fn reader(&self, source: ImageSource) -> impl FnOnce() -> Result<ReadImage, Unpasted> + use<> {
        let (at, (cx, cy)) = (self.at, self.centre);
        #[cfg(not(target_arch = "wasm32"))]
        let destination = self.destination.clone();
        move || {
            use base64::Engine as _;
            let (bytes, (w, h)) = source.decode()?;
            let density = lantern_fig_format::pixel_density(&bytes);
            let (w, h) = lantern_fig_format::placed_size(w, h, density, lantern_fig_engine::cmd::create::PLACED_IMAGE_MAX_SIDE);
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            // Centred in the view; Paste here puts its top-left at the point, as it does layers.
            let (x, y) = if at.is_some() { (cx, cy) } else { ((cx - w / 2.0).round(), (cy - h / 2.0).round()) };
            let params = json!({"data": b64, "name": "Pasted image.png", "x": x, "y": y});
            Ok(ReadImage {
                #[cfg(not(target_arch = "wasm32"))]
                edit: lantern_fig_engine::guard::run("file.import", || destination.prepare(&params)).ok(),
                params,
            })
        }
    }
}

fn takes_fill(doc: &lantern_fig_doc::Document, layer: lantern_fig_doc::NodeId) -> bool {
    doc.node(layer).is_some_and(|n| lantern_fig_engine::cmd::create::accepts_image_fill(&n.kind))
}

/// Read `source` on a worker, then paste it as `paste` says; at once where there is none (the
/// browser, or no window yet).
fn start_image(app: &mut FigApp, paste: ImagePaste, source: ImageSource) {
    let png = matches!(source, ImageSource::Png(_));
    let read = paste.reader(source);
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(ctx) = app.ui_context.clone() {
        let roots = lantern_fig_engine::file_access::current().or_else(|| app.automation_roots.clone());
        match crate::control_async::spawn_file_job("lantern-fig-paste", &ctx, roots, read) {
            Ok(result) => app.ui.paste_jobs.push(PasteJob { result, paste, png }),
            Err(e) => app.show_error(e.to_string()),
        }
        return;
    }
    let image = read();
    finish_image(app, paste, png, image);
}

/// Paste the images read since the last frame, in the order they were pasted.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn poll_images(app: &mut FigApp) {
    use std::sync::mpsc::TryRecvError;
    while let Some(job) = app.ui.paste_jobs.first() {
        let image = match job.result.try_recv() {
            Ok(image) => image,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(None),
        };
        let PasteJob { paste, png, .. } = app.ui.paste_jobs.remove(0);
        finish_image(app, paste, png, image);
    }
}

/// Place a pasted image that was read, or paste what else the clipboard held.
fn finish_image(app: &mut FigApp, paste: ImagePaste, png: bool, image: Result<ReadImage, Unpasted>) {
    let image = match image {
        Ok(image) => image,
        Err(Some(why)) => return app.toast(why),
        // An unreadable PNG: the clipboard may hold the pixels too.
        Err(None) => match png.then(|| clipboard_pixels(app)).flatten() {
            Some(pixels) => return start_image(app, paste, pixels),
            None => return paste_other(app, paste.text, true, paste.at, paste.centre),
        },
    };
    if dev_mode_refuses(app, "edit.paste") {
        return;
    }
    let ReadImage {
        mut params,
        #[cfg(not(target_arch = "wasm32"))]
        edit,
    } = image;
    let doc = app.session.docs.iter().find(|d| d.uid == paste.target.uid).map(|d| d.doc.clone());
    // One selected layer that can have fills takes the image as its top fill.
    if let Some(layer) = paste.fill.filter(|layer| doc.is_some_and(|doc| takes_fill(&doc, *layer))) {
        let params = json!({"data": params["data"].take(), "target": layer});
        crate::pending_open::run_in_target(app, paste.target, "image.place", params, FigApp::run);
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let destination = paste.destination;
    crate::pending_open::run_in_target(app, paste.target, "file.import", params, |app, command, params| {
        // The edit made for this very document goes in as it is; one changed since is edited anew.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(edit) = edit.filter(|_| app.session.ds().is_ok_and(|d| destination.current(d))) {
            let result = edit.apply(&mut app.session, &params);
            app.handle_ui_requests();
            app.observe_presentation();
            return result.map_err(|e| app.failed(command, &e)).ok();
        }
        app.run(command, params)
    });
}

const MAX_PASTED_IMAGE_PIXELS: u64 = 100_000_000;

fn with_pixel_size(png: Vec<u8>) -> Option<(Vec<u8>, (u32, u32))> {
    use image::ImageDecoder as _;
    let decoder = image::ImageReader::new(std::io::Cursor::new(&png)).with_guessed_format().ok()?.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PASTED_IMAGE_PIXELS {
        return None;
    }
    image::DynamicImage::from_decoder(decoder).ok()?;
    Some((png, (w, h)))
}

fn encoded(w: u32, h: u32, rgba: Vec<u8>) -> Option<Vec<u8>> {
    let img = image::RgbaImage::from_raw(w, h, rgba)?;
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

/// The text of a selection made only of text layers, one layer per line (None for any other
/// selection, or when there is no text).
pub(super) fn text_layers_text(doc: &lantern_fig_doc::Document, ids: &[lantern_fig_doc::NodeId]) -> Option<String> {
    let texts: Option<Vec<&str>> = ids.iter().map(|i| doc.node(*i).and_then(|n| n.kind.text()).map(|t| t.characters.as_str())).collect();
    texts.map(|t| t.join("\n")).filter(|t| !t.is_empty())
}

/// The layers as SVG text for other apps (None when the export fails).
pub(super) fn lantern_fig_svg_export(doc: &lantern_fig_doc::Document, ids: &[lantern_fig_doc::NodeId]) -> Option<String> {
    let bytes = lantern_fig_engine::cmd::file::export_bytes(doc, ids, lantern_fig_doc::ExportFormat::Svg, 1.0).ok()?;
    String::from_utf8(bytes).ok()
}
