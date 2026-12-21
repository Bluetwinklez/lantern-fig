// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! The file subcommands: info, export, convert, render and run.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use lantern_fig_doc::{Document, ExportFormat, ExportSetting, NodeId, NodeKind, PrintSettings, VdCompat};
use lantern_fig_engine::{BatchScope, BatchStep, Session};
use serde_json::{Value, json};

use crate::{CliError, CliResult, Io};

/// A document's or plugin's text as a terminal should show it: control characters escaped, and
/// everything else (quotes, backslashes in paths) left as it is.
pub(crate) fn plain(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { c.escape_default().to_string() } else { c.to_string() }).collect()
}

pub fn load(path: &str, io: &mut Io) -> CliResult<Document> {
    let (doc, notes) = load_noted(path)?;
    if ext(path) == "penpot" {
        for note in notes {
            errln!(io, "note: {note}");
        }
    }
    Ok(doc)
}

/// "can't open <path>" with the reason in plain words: the path is not said twice, and a zip
/// library's own wording ("EOCD") becomes "damaged".
pub(crate) fn open_failure(path: &str, why: &str) -> CliError {
    let why = why.strip_prefix(&format!("{path}: ")).unwrap_or(why);
    let lower = why.to_ascii_lowercase();
    let why = if lower.contains("eocd") || lower.contains("zip archive") || lower.contains("not a zip") {
        format!("the file is damaged or is not a document of this kind ({why})")
    } else {
        why.to_string()
    };
    CliError::Failed(format!("can't open {path}: {why}"))
}

/// The document with the loader's notes (repairs of a damaged file, or import warnings).
pub(crate) fn load_noted(path: &str) -> CliResult<(Document, Vec<String>)> {
    lantern_fig_engine::cmd::file::load(path).map_err(|e| open_failure(path, &e.to_string()))
}

fn ext(path: &str) -> String {
    Path::new(path).extension().and_then(OsStr::to_str).unwrap_or("").to_ascii_lowercase()
}

fn image_format(e: &str) -> Option<ExportFormat> {
    match e {
        "png" | "jpg" | "jpeg" | "svg" | "webp" | "pdf" | "xml" => ExportFormat::from_ext(e),
        _ => None,
    }
}

/// Stage bytes beside the destination and replace it atomically. Automation roots resolve and
/// check the destination themselves. Unconfined writes follow output symlinks, including links
/// whose target file has yet to be created.
fn write(path: &str, bytes: &[u8]) -> CliResult<()> {
    if let Some(dir) = Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
        lantern_fig_engine::file_access::create_dir_all(dir).map_err(|e| CliError::Failed(e.to_string()))?;
    }
    if lantern_fig_engine::file_access::current().is_some() {
        return lantern_fig_engine::file_access::write(path, bytes).map_err(|e| CliError::Failed(e.to_string()));
    }
    unconfined_output(Path::new(path))
        .and_then(|target| lantern_fig_format::write_file_atomic(&target, bytes))
        .map_err(|e| CliError::Failed(format!("{path}: {e}")))
}

fn unconfined_output(path: &Path) -> io::Result<PathBuf> {
    let mut target = path.to_path_buf();
    // Bound link chains, including cycles. Relative links are based at the link's parent.
    for _ in 0..40 {
        match std::fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_symlink() => target = target.with_file_name(std::fs::read_link(&target)?),
            Ok(meta) if meta.is_file() => return Ok(target),
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(target),
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidInput, "too many symbolic links"))
}

fn page_named(doc: &Document, name: Option<&str>) -> CliResult<NodeId> {
    match name {
        None => doc.first_open_page().or_else(|| doc.first_page()).ok_or_else(|| CliError::Failed("the document has no pages".into())),
        Some(n) => doc
            .pages
            .iter()
            .copied()
            .find(|p| doc.node(*p).is_some_and(|pn| pn.name == n))
            .or_else(|| doc.pages.iter().copied().find(|p| doc.node(*p).is_some_and(|pn| pn.name.eq_ignore_ascii_case(n))))
            .ok_or_else(|| {
                let names: Vec<String> = doc.pages.iter().filter_map(|p| doc.node(*p).map(|n| n.name.clone())).collect();
                CliError::Failed(format!("no page named `{n}` (pages: {})", names.join(", ")))
            }),
    }
}

fn find_node(doc: &Document, page: NodeId, q: &str) -> CliResult<NodeId> {
    if let Ok(id) = q.parse::<NodeId>()
        && doc.contains(id)
    {
        return Ok(id);
    }
    doc.find_by_name(q, Some(page))
        .into_iter()
        .find(|i| doc.node(*i).is_some_and(|n| n.name == q))
        .or_else(|| doc.find_by_name(q, None).into_iter().find(|i| doc.node(*i).is_some_and(|n| n.name == q)))
        .or_else(|| doc.find_by_name(q, Some(page)).into_iter().next())
        .ok_or_else(|| CliError::Failed(format!("no layer with id or name `{q}`")))
}

fn children(doc: &Document, page: NodeId) -> Vec<NodeId> {
    doc.node(page).map(|p| p.children.clone()).unwrap_or_default()
}

/// Render a page's content (with the page background) at `scale`, shrinking to fit 16384 px.
pub fn render_page(doc: &Document, page: NodeId, scale: f64) -> CliResult<lantern_fig_render::Pixmap> {
    let b = doc.page_content_bounds(page).ok_or_else(|| CliError::Failed("the page is empty: nothing to render".into()))?;
    if !(b.x0.is_finite() && b.y0.is_finite() && b.width().is_finite() && b.height().is_finite()) {
        return Err(CliError::Failed("the page bounds are not finite numbers: nothing to render".into()));
    }
    if !scale.is_finite() || scale <= 0.0 {
        return Err(CliError::Usage(format!("the scale must be a positive number, not {scale}")));
    }
    let (width, height) = ((b.width() * scale).ceil().max(1.0), (b.height() * scale).ceil().max(1.0));
    lantern_fig_render::check_pixels(width, height).map_err(CliError::Failed)?;
    let side = b.width().max(b.height()).max(1e-6);
    let scale = scale.min(16_384.0 / side);
    let view = lantern_fig_render::View {
        origin: (b.x0, b.y0),
        scale,
        width: (b.width() * scale).ceil().max(1.0) as u32,
        height: (b.height() * scale).ceil().max(1.0) as u32,
    };
    lantern_fig_render::render_view(doc, page, &view, &Default::default()).ok_or_else(|| CliError::Failed("render failed".into()))
}

/// Encode a render as the format extension `e` names, tagged with `doc`'s colour profile.
fn encode(doc: &Document, pix: &lantern_fig_render::Pixmap, e: &str) -> CliResult<Vec<u8>> {
    let format = ExportFormat::from_ext(e).unwrap_or_default();
    lantern_fig_render::encode_export(pix, format, doc.color_profile).map_err(CliError::Failed)
}

/// Whether `export` to `out` (in `format`, else by its extension) reports what it leaves out, so
/// `--strict` has something to hold it to.
pub(crate) fn export_reports_losses(format: Option<&str>, out: &str) -> bool {
    let format = format.map_or_else(|| ext(out), str::to_ascii_lowercase);
    matches!(format.as_str(), "fig" | "penpot" | "xml")
}

/// Whether `export` to `out` (in `format`, else by its extension) writes Android Vector Drawables.
pub(crate) fn export_writes_xml(format: Option<&str>, out: &str) -> bool {
    format.map_or_else(|| ext(out), str::to_ascii_lowercase) == "xml"
}

/// Whether writing a document to `out` reports what it leaves out (.fig, .penpot) or keeps
/// everything (.figcraft), so `--strict` has something to hold it to.
pub(crate) fn save_reports_losses(out: &str) -> bool {
    matches!(ext(out).as_str(), lantern_fig_format::EXTENSION | lantern_fig_format::LEGACY_EXTENSION | "fig" | "penpot")
}

/// What writing `out` left out or changed: a note each on stderr or, when `strict`, the failure that
/// keeps `out` from being written.
fn notes(out: &str, warnings: Vec<String>, strict: bool, io: &mut Io) -> CliResult<()> {
    if strict && !warnings.is_empty() {
        return Err(CliError::Failed(format!("{out} wasn't written (--strict): the export would leave out or change: {}", warnings.join("; "))));
    }
    for w in warnings {
        errln!(io, "note: {w}");
    }
    Ok(())
}

/// Write `doc` to `out`, choosing the format by extension. `strict`: fail, writing nothing, when
/// the format would leave something out.
pub fn write_doc(doc: &Document, page: NodeId, out: &str, strict: bool, io: &mut Io) -> CliResult<()> {
    write_doc_with_history(doc, page, out, strict, (&[], &[]), io)
}

/// [`write_doc`] for a document with a version history and branches: a native file keeps them; a
/// format without a history leaves them out, which `strict` counts as a loss.
pub fn write_doc_with_history(
    doc: &Document,
    page: NodeId,
    out: &str,
    strict: bool,
    (versions, branches): (&[lantern_fig_format::Version], &[lantern_fig_format::Branch]),
    io: &mut Io,
) -> CliResult<()> {
    write_doc_carrying(doc, page, out, strict, (versions, branches, &lantern_fig_format::Carried::default()), io)
}

/// [`write_doc_with_history`] also writing back, unchanged, what the input file held that wasn't
/// loaded (`carried`: versions, branches or a library past what is read from one file), which a
/// format without a history leaves out too.
pub fn write_doc_carrying(
    doc: &Document,
    page: NodeId,
    out: &str,
    strict: bool,
    (versions, branches, carried): (&[lantern_fig_format::Version], &[lantern_fig_format::Branch], &lantern_fig_format::Carried),
    io: &mut Io,
) -> CliResult<()> {
    let (all_versions, all_branches) = (versions.len() + carried.version_count(), branches.len() + carried.branch_count());
    let e = ext(out);
    if lantern_fig_format::is_native_extension(&e) {
        if let Some(dir) = Path::new(out).parent().filter(|d| !d.as_os_str().is_empty()) {
            lantern_fig_engine::file_access::create_dir_all(dir).map_err(|e| CliError::Failed(e.to_string()))?;
        }
        let thumb = lantern_fig_engine::cmd::file::thumbnail(doc);
        lantern_fig_engine::file_access::save_native_file_carrying(out, doc, thumb.as_deref(), (versions, branches, carried), &[], false, || Ok(()))
            .map_err(|e| CliError::Failed(e.to_string()))?;
        return Ok(());
    }
    let mut losses = Vec::new();
    if all_versions > 0 || all_branches > 0 {
        losses.push(format!("the version history ({all_versions} versions, {all_branches} branches) was left out"));
    }
    if carried.has_unloaded_library() {
        losses.push("the unloaded published library was left out".into());
    } else if !carried.is_empty() && losses.is_empty() {
        losses.push("unloaded archive content was left out".into());
    }
    if !matches!(e.as_str(), "fig" | "penpot") {
        notes(out, std::mem::take(&mut losses), strict, io)?;
    }
    let bytes = match e.as_str() {
        "json" => {
            let v = lantern_fig_format::to_json(doc).map_err(|e| CliError::Failed(e.to_string()))?;
            serde_json::to_vec_pretty(&v).map_err(|e| CliError::Failed(e.to_string()))?
        }
        "svg" => lantern_fig_svg::try_export_svg(&doc.in_srgb(), &children(doc, page), &Default::default())
            .map_err(|e| CliError::Failed(e.to_string()))?
            .into_bytes(),
        "png" | "jpg" | "jpeg" | "webp" => encode(doc, &render_page(doc, page, 1.0)?, &e)?,
        "pdf" => page_pdf(doc, page, &PrintSettings::default())?,
        "fig" => fig_bytes(doc, out, strict, losses, io)?,
        "penpot" => penpot_bytes(doc, out, strict, losses, io)?,
        "xml" => {
            let setting = ExportSetting { format: ExportFormat::from_ext("xml").unwrap_or_default(), ..Default::default() };
            let (bytes, warnings) = lantern_fig_engine::cmd::file::export_file(doc, &children(doc, page), &setting, 1.0).map_err(|e| CliError::Failed(e.to_string()))?;
            notes(out, warnings, strict, io)?;
            bytes
        }
        other => return Err(CliError::Usage(format!("unknown output format `.{other}` (.lfig, .json, .svg, .png, .jpg, .webp, .pdf, .xml, .fig, .penpot)"))),
    };
    write(out, &bytes)
}

/// `doc` as a `.fig` file (experimental) for `out`, with [`notes`] on what was left out.
fn fig_bytes(doc: &Document, out: &str, strict: bool, losses: Vec<String>, io: &mut Io) -> CliResult<Vec<u8>> {
    let (bytes, mut warnings) = lantern_fig_engine::cmd::file::fig_bytes(doc).map_err(|e| CliError::Failed(e.to_string()))?;
    warnings.extend(losses);
    notes(out, warnings, strict, io)?;
    Ok(bytes)
}

/// `doc` as a Penpot archive for `out`, with [`notes`] on what was left out.
fn penpot_bytes(doc: &Document, out: &str, strict: bool, losses: Vec<String>, io: &mut Io) -> CliResult<Vec<u8>> {
    let (bytes, mut warnings) = lantern_fig_engine::cmd::file::penpot_bytes(doc).map_err(|e| CliError::Failed(e.to_string()))?;
    warnings.extend(losses);
    notes(out, warnings, strict, io)?;
    Ok(bytes)
}

/// A page as PDF: its top-level frames one page each, or (without frames) everything on one page.
fn page_pdf(doc: &Document, page: NodeId, print: &PrintSettings) -> CliResult<Vec<u8>> {
    let r = if doc.top_frames(page).iter().any(|f| doc.node(*f).is_some_and(|n| n.visible)) {
        lantern_fig_engine::cmd::file::frames_pdf(doc, page, print).map(|(bytes, _)| bytes)
    } else {
        lantern_fig_engine::cmd::file::export_bytes_with(
            doc,
            &children(doc, page),
            &ExportSetting { format: ExportFormat::Pdf, print: *print, ..Default::default() },
            1.0,
        )
    };
    r.map_err(|e| CliError::Failed(e.to_string()))
}

pub fn info(path: &str, as_json: bool, io: &mut Io) -> CliResult<i32> {
    let (doc, notes) = load_noted(path)?;
    let pages: Vec<Value> = doc
        .pages
        .iter()
        .filter_map(|p| {
            let pn = doc.node(*p)?;
            let nodes = doc.subtree(*p).len().saturating_sub(1);
            let frames: Vec<Value> = pn
                .children
                .iter()
                .filter_map(|c| doc.node(*c))
                .filter(|n| n.kind.is_frame_like() || matches!(n.kind, NodeKind::Section { .. }))
                .map(|n| json!({"id": n.id, "name": n.name, "type": n.kind.type_name(), "width": n.width, "height": n.height}))
                .collect();
            Some(json!({"id": p, "name": pn.name, "nodes": nodes, "topLevel": pn.children.len(), "frames": frames}))
        })
        .collect();
    let missing = lantern_fig_engine::fonts::missing(&doc);
    let v = json!({
        "file": path,
        "name": doc.name,
        "nodes": doc.node_count(),
        "pages": pages,
        "styles": doc.styles.len(),
        "variables": doc.variables.variables.len(),
        "images": doc.images.len(),
        "notes": notes,
        "missingFonts": missing.iter().map(|m| json!({"family": m.family, "layers": m.layers})).collect::<Vec<_>>(),
    });
    if as_json {
        outln!(io, "{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return Ok(0);
    }
    for n in &notes {
        errln!(io, "note: {}", plain(&n.to_string()));
    }
    outln!(
        io,
        "{} — {} ({} nodes, {} styles, {} variables, {} images)",
        plain(path),
        plain(&doc.name),
        doc.node_count(),
        doc.styles.len(),
        doc.variables.variables.len(),
        doc.images.len()
    );
    for p in &pages {
        outln!(io, "page {} \"{}\": {} nodes, {} top-level", p["id"], plain(p["name"].as_str().unwrap_or("")), p["nodes"], p["topLevel"]);
        for f in p["frames"].as_array().into_iter().flatten() {
            outln!(
                io,
                "  {} {} \"{}\" {}×{}",
                f["id"],
                f["type"].as_str().unwrap_or(""),
                plain(f["name"].as_str().unwrap_or("")),
                f["width"],
                f["height"]
            );
        }
    }
    for m in &missing {
        let layers = if m.layers == 1 { "text layer" } else { "text layers" };
        outln!(io, "missing font \"{}\": {} {layers} (drawn in a fallback font)", plain(&m.family), m.layers);
    }
    Ok(0)
}

/// The file name a layer exports to: the app's rule ([`lantern_fig_engine::cmd::file::safe_file_name`],
/// so `/` becomes `_` too), without leading or trailing spaces and dots, at most 100 characters
/// and 200 bytes (file systems allow 255, and a number and the extension still fit).
fn sanitize(name: &str) -> String {
    let s = lantern_fig_engine::cmd::file::safe_file_name(name);
    let s = s.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let cap = |s: &str| s.char_indices().take(100).take_while(|(i, c)| i + c.len_utf8() <= 200).map(|(_, c)| c).collect::<String>();
    // Truncation can expose a device name; its escape must still fit the limits.
    let s = lantern_fig_engine::file_access::escape_device_names(&cap(s));
    if s.is_empty() { "layer".into() } else { cap(&s) }
}

/// What `export` exports and how.
pub struct Target {
    pub format: Option<String>,
    pub scale: f64,
    pub page: Option<String>,
    pub node: Option<String>,
    /// PDF only.
    pub print: PrintSettings,
    /// Android Vector Drawable (XML) only.
    pub vd_compat: VdCompat,
    /// Fail, writing nothing, when the export would leave something out (`.fig`, `.penpot` and XML).
    pub strict: bool,
    /// An app project's folder layout (`file.exportLayers`): flat, flutter, ios or android.
    pub layout: Option<String>,
}

/// What a folder export writes: `target`, else the page's top-level frames, else its top-level layers.
fn folder_ids(doc: &Document, page: NodeId, target: Option<NodeId>) -> Vec<NodeId> {
    if let Some(t) = target {
        return vec![t];
    }
    let kids = children(doc, page);
    let frames: Vec<NodeId> = kids.iter().copied().filter(|i| doc.node(*i).is_some_and(|n| n.kind.is_frame_like())).collect();
    if frames.is_empty() { kids } else { frames }
}

pub fn export(file: &str, out: &str, t: &Target, io: &mut Io) -> CliResult<i32> {
    let layout = t.layout.as_deref().filter(|l| *l != "flat");
    // A layout writes a folder: an image, `.fig` or `.penpot` file name would write something else.
    if let Some(layout) = layout
        && (image_format(&ext(out)).is_some() || matches!(ext(out).as_str(), "fig" | "penpot"))
    {
        return Err(CliError::Usage(format!("--layout {layout} writes a folder: give --out a folder, not {out}")));
    }
    let doc = load(file, io)?;
    // `.fig`: the whole file.
    if t.format.as_deref().map_or(ext(out) == "fig", |f| f.eq_ignore_ascii_case("fig")) {
        write(out, &fig_bytes(&doc, out, t.strict, Vec::new(), io)?)?;
        outln!(io, "{out}");
        return Ok(0);
    }
    if t.format.as_deref().map_or(ext(out) == "penpot", |f| f.eq_ignore_ascii_case("penpot")) {
        write(out, &penpot_bytes(&doc, out, t.strict, Vec::new(), io)?)?;
        outln!(io, "{out}");
        return Ok(0);
    }
    let page = page_named(&doc, t.page.as_deref())?;
    let (scale, node, print) = (t.scale, t.node.as_deref(), &t.print);
    let fmt = match t.format.as_deref() {
        Some(f) => image_format(&f.to_ascii_lowercase())
            .ok_or_else(|| CliError::Usage(format!("unknown --format `{f}` (png|jpg|svg|webp|pdf|xml|fig|penpot)")))?,
        None => image_format(&ext(out)).unwrap_or(ExportFormat::Png),
    };
    let target = node.map(|q| find_node(&doc, page, q)).transpose()?;
    let single = image_format(&ext(out)).is_some();
    if let Some(layout) = layout {
        let ids = folder_ids(&doc, page, target);
        if ids.is_empty() {
            return Err(CliError::Failed("the page is empty: nothing to export".into()));
        }
        let mut s = Session::with_document(doc);
        let r = s.execute("file.exportLayers", &json!({"ids": ids, "layout": layout, "dir": out})).map_err(|e| CliError::Failed(e.to_string()))?;
        for f in r["files"].as_array().into_iter().flatten() {
            outln!(io, "{}", f["path"].as_str().unwrap_or_default());
        }
        // The engine stops at its file limit; the layers past it were not written.
        let skipped = r["skipped"].as_u64().unwrap_or(0);
        if skipped > 0 {
            return Err(CliError::Failed(format!(
                "{skipped} of {} layers weren't written: too many files for one export (pick fewer with --node)",
                ids.len()
            )));
        }
        return Ok(0);
    }
    // The bytes and what an Android Vector Drawable changed or left out, like the .fig notes.
    let bytes_of = |ids: &[NodeId]| {
        let setting = ExportSetting { format: fmt, print: *print, vd_compat: t.vd_compat, ..Default::default() };
        lantern_fig_engine::cmd::file::export_file(&doc, ids, &setting, scale).map_err(|e| CliError::Failed(e.to_string()))
    };
    if single {
        let (bytes, warnings) = match target {
            Some(t) => bytes_of(&[t])?,
            None if fmt == ExportFormat::Pdf => (page_pdf(&doc, page, print)?, Vec::new()),
            None => bytes_of(&children(&doc, page))?,
        };
        notes(out, warnings, t.strict, io)?;
        write(out, &bytes)?;
        outln!(io, "{out}");
        return Ok(0);
    }
    // `--strict` writes the folder only once every file in it is known to leave nothing out.
    if !t.strict {
        lantern_fig_engine::file_access::create_dir_all(out).map_err(|e| CliError::Failed(e.to_string()))?;
    }
    let ids = folder_ids(&doc, page, target);
    if ids.is_empty() {
        return Err(CliError::Failed("the page is empty: nothing to export".into()));
    }
    let (mut pending, mut left_out) = (Vec::new(), Vec::new());
    let mut used = std::collections::BTreeSet::new();
    let mut next_suffix: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for id in ids {
        let base = sanitize(doc.node(id).map(|n| n.name.as_str()).unwrap_or("layer"));
        let base_lower = base.to_lowercase();
        let next = next_suffix.entry(base_lower).or_insert(1);
        let name = loop {
            let k = *next;
            *next += 1;
            let candidate = if k == 1 { base.clone() } else { format!("{base} {k}") };
            if used.insert(candidate.to_lowercase()) {
                break candidate;
            }
        };
        let path = Path::new(out).join(format!("{name}.{}", fmt.ext())).to_string_lossy().into_owned();
        let (bytes, warnings) = bytes_of(&[id])?;
        if t.strict {
            for w in warnings {
                if !left_out.contains(&w) {
                    left_out.push(w);
                }
            }
            pending.push((path, bytes));
            continue;
        }
        notes(&path, warnings, false, io)?;
        write(&path, &bytes)?;
        outln!(io, "{path}");
    }
    if t.strict {
        notes(out, left_out, true, io)?;
        lantern_fig_engine::file_access::create_dir_all(out).map_err(|e| CliError::Failed(e.to_string()))?;
        for (path, bytes) in pending {
            write(&path, &bytes)?;
            outln!(io, "{path}");
        }
    }
    Ok(0)
}

fn refuse_dropping_images(input: &str, out: &str, images_left_out: usize) -> CliResult<()> {
    if images_left_out > 0 && lantern_fig_engine::file_access::same_file(input, out) {
        return Err(CliError::Failed(format!(
            "{out} wasn't written: {images_left_out} of its images weren't loaded (together they pass what Lantern Fig reads from one file), and writing over it would delete them. Write to another path; {input} keeps them."
        )));
    }
    Ok(())
}

fn refuse_dropping_images_from_script(input: Option<(&str, usize)>, active: &lantern_fig_engine::DocState, out: &str) -> CliResult<()> {
    if let Some((input, images_left_out)) = input {
        refuse_dropping_images(input, out, images_left_out)?;
    }
    if let Some(images_left_out) = active.images_lost_saving_to(out) {
        refuse_dropping_images(out, out, images_left_out)?;
    }
    Ok(())
}

pub fn convert(input: &str, out: &str, page: Option<&str>, strict: bool, io: &mut Io) -> CliResult<i32> {
    let (loaded, _) = lantern_fig_engine::cmd::file::load_path(input, None).map_err(|e| open_failure(input, &e.to_string()))?;
    refuse_dropping_images(input, out, loaded.images_past_budget)?;
    if ext(input) == "penpot" {
        for note in &loaded.issues {
            errln!(io, "note: {note}");
        }
    }
    let doc = &loaded.doc;
    let page = page_named(doc, page)?;
    write_doc_carrying(doc, page, out, strict, (loaded.versions.as_slice(), loaded.branches.as_slice(), &loaded.carried), io)?;
    outln!(io, "{out}");
    Ok(0)
}

pub fn render(file: &str, out: &str, scale: f64, page: Option<&str>, io: &mut Io) -> CliResult<i32> {
    let doc = load(file, io)?;
    let page = page_named(&doc, page)?;
    let e = ext(out);
    if !matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp") {
        return Err(CliError::Usage(format!("render writes .png, .jpg or .webp, not `{out}`")));
    }
    let pix = render_page(&doc, page, scale)?;
    write(out, &encode(&doc, &pix, &e)?)?;
    outln!(io, "{out} ({}×{})", pix.width(), pix.height());
    Ok(0)
}

/// Parse a script: a JSON array of steps, `{"commands": [...]}`, or JSON lines.
pub fn parse_script(text: &str) -> Result<Vec<BatchStep>, String> {
    let steps: Vec<Value> = match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(a)) => a,
        Ok(Value::Object(o)) if o.contains_key("commands") => {
            o.get("commands").and_then(Value::as_array).cloned().ok_or("`commands` must be an array")?
        }
        Ok(v @ Value::Object(_)) => vec![v],
        Ok(_) => return Err("a script is an array of {\"command\", \"params\"} objects".into()),
        // A script that starts like an array is one document: its own error says where it went
        // wrong, where reading it as lines would only report the first line's.
        Err(e) if text.trim_start().starts_with('[') => {
            return Err(format!("the script is not valid JSON: {e}"));
        }
        Err(_) => text
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with("//"))
            .map(|(i, l)| serde_json::from_str::<Value>(l).map_err(|e| format!("line {}: {e}", i + 1)))
            .collect::<Result<_, _>>()?,
    };
    steps
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            let cmd = s.get("command").and_then(Value::as_str).ok_or_else(|| format!("step {i}: `command` (a string) is required"))?;
            lantern_fig_engine::batch::refuse_unknown_step_keys(i, &s).map_err(|e| e.to_string())?;
            let params = match s.get("params") {
                None | Some(Value::Null) => json!({}),
                Some(p @ Value::Object(_)) => p.clone(),
                Some(_) => return Err(format!("step {i} ({cmd}): `params` must be an object")),
            };
            let name = lantern_fig_engine::batch::step_name(i, &s).map_err(|e| e.to_string())?;
            Ok(BatchStep { name, ..BatchStep::new(cmd, params) })
        })
        .collect()
}

/// The largest script `run` reads (one may carry images as base64): a device, a pipe or a larger
/// file is refused before it is read (#1114).
pub const MAX_SCRIPT: u64 = 1 << 30;

pub fn run_script(script: &str, input: Option<&str>, out: Option<&str>, strict: bool, io: &mut Io) -> CliResult<i32> {
    let bytes = lantern_fig_engine::file_access::read_capped(script, MAX_SCRIPT).map_err(|e| CliError::Failed(e.to_string()))?;
    let text = String::from_utf8(bytes).map_err(|_| CliError::Failed(format!("{script}: not UTF-8")))?;
    let steps = parse_script(&text).map_err(|e| CliError::Failed(format!("{script}: {e}")))?;
    let (mut s, input_images_left_out) = match input {
        Some(path) => {
            let mut s = Session::empty();
            s.execute("file.open", &json!({"path": path})).map_err(|e| open_failure(path, &e.to_string()))?;
            let left_out = s.ds().map_err(|e| CliError::Failed(e.to_string()))?.images_lost_saving_to(path).unwrap_or(0);
            (s, left_out)
        }
        None => (Session::new(), 0),
    };
    // One undo step and all-or-nothing, the way the same commands behave through `command.batch`
    // (MCP, the control channel, plugins): `{"$step": n}` and `{"$ref": "name"}` resolve against the
    // steps before it, and a step that fails takes the whole script back instead of leaving the
    // earlier steps applied. The result lines are held back until the script is through, so none of
    // them reports work that was rolled back.
    let mut scope = BatchScope::new(&steps).map_err(|e| CliError::Failed(format!("{script}: {e}")))?;
    let mut failed_at = 0;
    let outcome = s.grouped(&format!("run {script}"), |s| {
        for (i, step) in steps.iter().enumerate() {
            failed_at = i;
            s.batch_step(&mut scope, &step.command, &step.params)?;
            s.ui_requests.clear();
        }
        Ok(())
    });
    if let Err(e) = outcome {
        let cmd = steps.get(failed_at).map_or("", |step| step.command.as_str());
        let i = failed_at;
        outln!(io, "{}", json!({"step": i, "command": cmd, "ok": false, "error": e.to_string(), "rolledBack": true}));
        // Plugin-supplied text: escape terminal controls and line breaks.
        errln!(io, "error: step {i} ({}) failed: {}", plain(cmd), plain(&e.to_string()));
        errln!(io, "the script's document changes were rolled back");
        return Ok(1);
    }
    for (i, (step, v)) in steps.iter().zip(scope.results()).enumerate() {
        outln!(io, "{}", json!({"step": i, "command": step.command, "ok": true, "result": v}));
    }
    if let Some(out) = out {
        let ds = s.ds().map_err(|e| CliError::Failed(e.to_string()))?;
        refuse_dropping_images_from_script(input.map(|input| (input, input_images_left_out)), ds, out)?;
        if lantern_fig_format::is_native_extension(&ext(out)) {
            // Through the engine, so the version history is kept.
            write(out, &lantern_fig_engine::cmd::file::file_bytes_at(ds, out).map_err(|e| CliError::Failed(e.to_string()))?)?;
        } else {
            write_doc(&ds.doc, ds.page, out, strict, io)?;
        }
        errln!(io, "wrote {out}");
    }
    Ok(0)
}

/// Link the components of `file` (a `.figcraft`) to their code as `mappings` (a
/// `figcraft.connect.json`) says, and save it in place unless `dry_run`. Prints what was linked;
/// entries that were skipped are warnings on stderr, and linking nothing fails (exit code 1).
pub fn connect_publish(file: &str, mappings: &str, dry_run: bool, io: &mut Io) -> CliResult<i32> {
    if !lantern_fig_format::is_native_extension(&ext(file)) {
        return Err(CliError::Usage(format!("{file}: connect publish saves code links in a .lfig or .figcraft file")));
    }
    let mut s = Session::empty();
    s.execute("file.open", &json!({"path": file})).map_err(|e| open_failure(file, &e.to_string()))?;
    let r = s.execute("codeConnect.import", &json!({"path": mappings})).map_err(|e| CliError::Failed(format!("{mappings}: {e}")))?;
    for w in r["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        errln!(io, "warning: {w}");
    }
    let linked = r["linked"].as_u64().unwrap_or(0);
    if linked == 0 {
        errln!(io, "error: no component of {file} matches a link in {mappings}: nothing published");
        return Ok(1);
    }
    if dry_run {
        outln!(io, "{linked} component link(s) from {mappings} would be published to {file} (dry run: not saved)");
        return Ok(0);
    }
    // The engine's save: written whole or not at all, with the file's version history.
    s.execute("file.save", &json!({})).map_err(|e| CliError::Failed(format!("can't save {file}: {e}")))?;
    outln!(io, "published {linked} component link(s) from {mappings} to {file}");
    Ok(0)
}

#[cfg(test)]
mod tests {
    /// Streams that swallow what a command writes.
    macro_rules! io {
        () => {
            &mut Io { out: &mut Vec::new(), err: &mut Vec::new() }
        };
    }

    use super::*;

    /// `info` and a script's failure print what a file and its steps name, controls escaped.
    #[test]
    fn info_and_a_failed_script_print_what_they_were_given() {
        let dir = std::env::temp_dir().join(format!("lantern-fig-cli-plain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (svg, script) = (dir.join("a.svg"), dir.join("s.json"));
        std::fs::write(&svg, r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>"#).unwrap();
        std::fs::write(&script, r#"[{"command":"no.such\u001b"}]"#).unwrap();
        assert_eq!(info(svg.to_str().unwrap(), false, io!()).unwrap(), 0);
        assert_eq!(run_script(script.to_str().unwrap(), None, None, false, io!()).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plain_escapes_controls_and_leaves_quotes_and_paths() {
        assert_eq!(plain("a\u{1b}[31m\nb"), r"a\u{1b}[31m\nb");
        assert_eq!(plain(r"Bob's C:\files"), r"Bob's C:\files");
    }

    #[test]
    fn script_formats() {
        assert_eq!(parse_script(r#"[{"command":"a"},{"command":"b","params":{"x":1}}]"#).unwrap().len(), 2);
        assert_eq!(parse_script(r#"{"commands":[{"command":"a"}]}"#).unwrap().len(), 1);
        assert_eq!(parse_script("{\"command\":\"a\"}\n\n// note\n{\"command\":\"b\"}\n").unwrap().len(), 2);
        assert!(parse_script("[{\"params\":{}}]").is_err());
        assert!(parse_script("[{\"command\":\"a\",\"params\":3}]").is_err());
        assert!(parse_script("not json\n").is_err());
        assert!(parse_script("42").is_err());
        // `args` for `params` would run the step without them (#1413).
        let e = parse_script(r#"[{"command":"a"},{"command":"b","args":{"x":1}}]"#).unwrap_err().to_string();
        assert!(e.contains("step 1: unknown key `args`"), "{e}");
    }

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize("Home / Hero"), "Home _ Hero");
        assert_eq!(sanitize("../.."), "_");
        assert_eq!(sanitize(""), "layer");
        assert_eq!(sanitize("CON"), "_CON");
        assert_eq!(sanitize(" .nul.txt. "), "_nul.txt");
        assert_eq!(sanitize("COM1"), "_COM1");
        assert_eq!(sanitize("HomeCON"), "HomeCON");
        // The same characters the app's export keeps (#1154): only what file systems refuse goes.
        assert_eq!(sanitize("Homepage - desktop (live + verbeteringen)"), "Homepage - desktop (live + verbeteringen)");
        assert_eq!(sanitize("Q&A, 50% #1 [v2] {x} ~é"), "Q&A, 50% #1 [v2] {x} ~é");
        assert_eq!(sanitize("a\\b:c*d?e\"f<g>h|i\tj"), "a_b_c_d_e_f_g_h_i_j");
        assert_eq!(sanitize(" .hidden. "), "hidden");
        assert_eq!(sanitize(" . .name. . "), "name", "spaces and dots at the edges, mixed");
        assert_eq!(sanitize(&"x".repeat(300)).chars().count(), 100);
        assert_eq!(sanitize(&"\u{1F600}".repeat(100)), "\u{1F600}".repeat(50), "at most 200 bytes, whole characters");
    }

    #[test]
    fn sanitizes_names_that_become_devices_at_the_character_limit() {
        assert_eq!(sanitize(&format!("CON{}X", " ".repeat(97))), format!("_CON{}", " ".repeat(96)));
    }

    #[test]
    fn sanitizes_names_that_become_devices_at_the_byte_limit() {
        assert_eq!(sanitize(&format!("NUL{}  X", "\u{2003}".repeat(65))), format!("_NUL{} ", "\u{2003}".repeat(65)));
    }

    #[test]
    fn default_page_skips_leading_divider() {
        let mut doc = Document::new("divider");
        let page = doc.first_page().unwrap();
        doc.create(page, lantern_fig_doc::NodeKind::Frame, "First", 0.0, 0.0, 40.0, 30.0).unwrap();
        let divider = doc.add_page("- Divider");
        doc.pages.retain(|p| *p != divider);
        doc.pages.insert(0, divider);
        assert!(doc.is_divider(divider));
        assert_eq!(page_named(&doc, None).unwrap(), page);
        assert_eq!(page_named(&doc, Some("- Divider")).unwrap(), divider);
        let pm = render_page(&doc, page_named(&doc, None).unwrap(), 1.0).unwrap();
        assert_eq!((pm.width(), pm.height()), (40, 30));
        assert!(render_page(&doc, divider, 1.0).is_err());
    }

    #[test]
    fn render_past_the_pixel_cap_says_the_export_is_too_large() {
        let mut doc = Document::new("big");
        let page = doc.first_page().unwrap();
        doc.create(page, lantern_fig_doc::NodeKind::Frame, "Frame", 0.0, 0.0, 400.0, 300.0).unwrap();
        let err = render_page(&doc, page, 64.0).err().unwrap();
        assert!(matches!(&err, CliError::Failed(m) if m.starts_with("export too large (25600x19200")), "{err:?}");
    }

    #[test]
    fn export_depth_errors_preserve_conversion_destinations() {
        let mut doc = Document::new("export depth");
        let page = doc.first_page().unwrap();
        let root = doc.create(page, lantern_fig_doc::NodeKind::Frame, "root", 0.0, 0.0, 32.0, 32.0).unwrap();
        let mut parent = root;
        for _ in 1..257 {
            parent = doc.create(parent, lantern_fig_doc::NodeKind::Group, "group", 0.0, 0.0, 32.0, 32.0).unwrap();
        }
        doc.create(parent, lantern_fig_doc::NodeKind::Rectangle, "leaf", 0.0, 0.0, 8.0, 8.0).unwrap();
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("lantern-fig-cli-export-depth-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        for ext in ["svg", "pdf"] {
            let path = dir.join(format!("previous.{ext}"));
            std::fs::write(&path, b"previous export").unwrap();
            let CliError::Failed(error) = write_doc(&doc, page, path.to_str().unwrap(), false, io!()).unwrap_err() else {
                panic!("depth overflow must be an operation failure");
            };
            assert!(error.contains("maximum export depth of 256"), "{ext}: {error}");
            assert!(error.contains("select an inner layer"), "{ext}: {error}");
            assert_eq!(std::fs::read(&path).unwrap(), b"previous export");
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn doc_with_history() -> (Document, Vec<lantern_fig_format::Version>) {
        let mut doc = Document::new("history");
        let page = doc.first_page().unwrap();
        doc.create(page, NodeKind::Frame, "Frame", 0.0, 0.0, 40.0, 30.0).unwrap();
        let version = lantern_fig_format::Version::new("v1", "First", "", 1, std::sync::Arc::new(doc.clone()));
        (doc, vec![version])
    }

    /// `convert` keeps the versions of a native file, to another path and over itself, and `.figcraft` to `.lfig`.
    #[test]
    fn convert_keeps_the_version_history() {
        let dir = temp_dir("convert-history");
        let (doc, versions) = doc_with_history();
        let page = doc.first_page().unwrap();
        for (from, to) in [("a.lfig", "b.lfig"), ("old.figcraft", "new.lfig")] {
            let (from, to) = (dir.join(from), dir.join(to));
            write_doc_with_history(&doc, page, from.to_str().unwrap(), false, (&versions, &[]), io!()).unwrap();
            convert(from.to_str().unwrap(), to.to_str().unwrap(), None, true, io!()).unwrap();
            let (loaded, _) = lantern_fig_engine::cmd::file::load_path(to.to_str().unwrap(), None).unwrap();
            assert_eq!(loaded.versions.len(), 1, "{to:?}");
            assert_eq!(loaded.versions[0].id, "v1");
        }
        let same = dir.join("a.lfig");
        let same = same.to_str().unwrap();
        convert(same, same, None, false, io!()).unwrap();
        let (loaded, _) = lantern_fig_engine::cmd::file::load_path(same, None).unwrap();
        assert_eq!(loaded.versions.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `--strict` counts a history a format can't hold as a loss, and writes nothing.
    #[test]
    fn strict_counts_the_history_a_format_leaves_out() {
        let dir = temp_dir("strict-history");
        let (doc, versions) = doc_with_history();
        let page = doc.first_page().unwrap();
        let out = dir.join("out.penpot");
        let err = write_doc_with_history(&doc, page, out.to_str().unwrap(), true, (&versions, &[]), io!()).unwrap_err();
        assert!(matches!(&err, CliError::Failed(m) if m.contains("version history")), "{err:?}");
        assert!(!out.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("lantern-fig-cli-{tag}-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    /// A script path that is a folder or a device is refused before anything is read (#1114).
    #[test]
    fn a_script_that_isnt_a_regular_file_is_refused() {
        let dir = temp_dir("script-caps");
        let mut bad = vec![dir.to_string_lossy().into_owned()];
        if cfg!(unix) {
            bad.push("/dev/zero".into());
        }
        for path in bad {
            let Err(CliError::Failed(e)) = run_script(&path, None, None, false, io!()) else { panic!("{path} ran") };
            assert!(e.contains("is a folder, not a file") || e.contains("isn't a regular file"), "{path}: {e}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `connect publish` links the file's components as the mappings say and saves the file in
    /// place; a dry run saves nothing, and mappings that link nothing fail.
    #[test]
    fn connect_publish_links_components_and_saves_the_file() {
        let dir = temp_dir("connect");
        let file = dir.join("ui.figcraft");
        let file = file.to_str().unwrap();
        let mut s = Session::new();
        let frame = s.execute("frame.create", &json!({"x": 0, "y": 0, "width": 100, "height": 40, "name": "Card"})).unwrap();
        s.execute("component.create", &json!({"ids": [frame["id"]]})).unwrap();
        s.execute("file.saveAs", &json!({"path": file})).unwrap();
        let mappings = dir.join("figcraft.connect.json");
        let link =
            |component: &str| json!({"component": component, "language": "react", "importPath": "@acme/ui", "name": "Card", "template": "<Card />"});
        std::fs::write(&mappings, json!({"version": 1, "links": [link("Card"), link("Nope")]}).to_string()).unwrap();
        let mappings = mappings.to_str().unwrap();
        let links = || {
            let mut s = Session::empty();
            s.execute("file.open", &json!({"path": file})).unwrap();
            let doc = s.doc().unwrap();
            doc.nodes().filter(|n| n.name == "Card").map(|n| n.code_links.len()).sum::<usize>()
        };

        assert_eq!(connect_publish(file, mappings, true, io!()).unwrap(), 0);
        assert_eq!(links(), 0, "a dry run saves nothing");
        assert_eq!(connect_publish(file, mappings, false, io!()).unwrap(), 0, "an unknown component is only a warning");
        assert_eq!(links(), 1, "Card is linked to its code in the saved file");

        let none = dir.join("none.json");
        std::fs::write(&none, json!({"version": 1, "links": [link("Nope")]}).to_string()).unwrap();
        assert_eq!(connect_publish(file, none.to_str().unwrap(), false, io!()).unwrap(), 1);
        assert!(matches!(connect_publish(dir.join("ui.svg").to_str().unwrap(), mappings, false, io!()), Err(CliError::Usage(_))));
        assert!(matches!(connect_publish(file, dir.join("missing.json").to_str().unwrap(), false, io!()), Err(CliError::Failed(_))));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A script resolves `{"$step": n}` like the same commands through `command.batch`. Each step
    /// used to run on its own, so the reference reached `parent` unresolved, `node.create` read it
    /// as "no parent" and the layer landed on the page — with every step reporting success.
    #[test]
    fn a_script_puts_a_layer_in_a_layer_an_earlier_step_made() {
        let dir = temp_dir("run-step");
        let script = dir.join("script.json");
        std::fs::write(
            &script,
            r#"[
                {"command": "node.create", "params": {"type": "frame", "name": "Card", "x": 0, "y": 0, "width": 200, "height": 100}},
                {"command": "node.create", "params": {"type": "rectangle", "name": "child", "parent": {"$step": 0}, "x": 10, "y": 10, "width": 20, "height": 20}}
            ]"#,
        )
        .unwrap();
        let out = dir.join("out.figcraft");
        assert_eq!(run_script(script.to_str().unwrap(), None, Some(out.to_str().unwrap()), false, io!()).unwrap(), 0);

        let mut s = Session::empty();
        s.execute("file.open", &json!({"path": out.to_str().unwrap()})).unwrap();
        let doc = s.doc().unwrap();
        let page = s.page().unwrap();
        let top = doc.node(page).unwrap().children.clone();
        assert_eq!(top.len(), 1, "only the frame is top level, not the rectangle too");
        assert_eq!(doc.node(top[0]).unwrap().name, "Card");
        let inner = doc.node(top[0]).unwrap().children.clone();
        assert_eq!(inner.len(), 1, "the rectangle went inside the frame");
        assert_eq!(doc.node(inner[0]).unwrap().name, "child");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A script names its steps with `as` and reads paths into their results, like `command.batch`.
    #[test]
    fn a_script_refers_to_named_steps_and_paths() {
        let dir = temp_dir("run-ref");
        let script = dir.join("script.json");
        std::fs::write(
            &script,
            r#"[
                {"command": "node.create", "as": "card", "params": {"type": "frame", "name": "Card", "x": 0, "y": 0, "width": 200, "height": 100}},
                {"command": "edit.duplicate", "as": "copy", "params": {"ids": [{"$ref": "card"}]}},
                {"command": "node.set", "params": {"ids": [{"$ref": "copy", "field": "ids/0"}], "props": {"name": "Copy"}}}
            ]"#,
        )
        .unwrap();
        let out = dir.join("out.figcraft");
        assert_eq!(run_script(script.to_str().unwrap(), None, Some(out.to_str().unwrap()), false, io!()).unwrap(), 0);

        let mut s = Session::empty();
        s.execute("file.open", &json!({"path": out.to_str().unwrap()})).unwrap();
        let doc = s.doc().unwrap();
        let top = doc.node(s.page().unwrap()).unwrap().children.clone();
        let names: Vec<_> = top.iter().map(|id| doc.node(*id).unwrap().name.clone()).collect();
        assert_eq!(names, ["Card", "Copy"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Two steps with one name fail before anything runs.
    #[test]
    fn a_script_with_a_name_twice_runs_nothing() {
        let dir = temp_dir("run-dup-name");
        let script = dir.join("script.json");
        std::fs::write(&script, r#"[{"command": "select.none", "as": "a"}, {"command": "select.none", "as": "a"}]"#).unwrap();
        let Err(CliError::Failed(e)) = run_script(script.to_str().unwrap(), None, None, false, io!()) else { panic!("a name twice must fail") };
        assert!(e.contains("step 1: `as` \"a\" is already step 0's name"), "{e}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A step that fails takes the whole script back: nothing is written, and the failure says so.
    #[test]
    fn a_failed_step_leaves_no_output() {
        let dir = temp_dir("run-rollback");
        let script = dir.join("script.json");
        std::fs::write(
            &script,
            r#"[
                {"command": "node.create", "params": {"type": "frame", "name": "Card", "x": 0, "y": 0, "width": 200, "height": 100}},
                {"command": "node.set", "params": {"ids": [99999], "props": {"name": "nope"}}}
            ]"#,
        )
        .unwrap();
        let out = dir.join("out.figcraft");
        // The failure is the script's, not the call's: the CLI reports it and exits non-zero.
        assert_eq!(run_script(script.to_str().unwrap(), None, Some(out.to_str().unwrap()), false, io!()).unwrap(), 1);
        assert!(!out.exists(), "a script that failed writes nothing");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_script_output_over_its_input_is_refused_whichever_tab_the_script_left_active() {
        let dir = temp_dir("script-images-left-out");
        let input = dir.join("big.figcraft");
        std::fs::write(&input, b"kept").unwrap();
        let link = dir.join("link.figcraft");
        std::fs::hard_link(&input, &link).unwrap();
        let (input, link, other) = (input.to_str().unwrap(), link.to_str().unwrap(), dir.join("other.figcraft"));
        let duplicate = Session::new();
        let active = duplicate.ds().unwrap();

        for out in [input, link] {
            let refused = refuse_dropping_images_from_script(Some((input, 3)), active, out);
            assert!(matches!(&refused, Err(CliError::Failed(m)) if m.contains("3 of its images")), "{out}");
        }
        assert!(refuse_dropping_images_from_script(Some((input, 3)), active, other.to_str().unwrap()).is_ok());
        assert!(refuse_dropping_images_from_script(Some((input, 0)), active, input).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod polish_tests {
    use super::*;

    #[test]
    fn the_path_is_said_once_and_zip_jargon_is_translated() {
        let CliError::Failed(m) = open_failure("a.lfig", "a.lfig: The system cannot find the file") else { panic!() };
        assert_eq!(m, "can't open a.lfig: The system cannot find the file");
        let CliError::Failed(m) = open_failure("a.lfig", "invalid Zip archive: Could not find EOCD") else { panic!() };
        assert!(m.contains("damaged") && m.starts_with("can't open a.lfig"), "{m}");
    }

    #[test]
    fn a_broken_script_array_reports_its_own_error() {
        let e = parse_script("[{\"command\": \"a\"},\n{\"command\": ]").unwrap_err();
        assert!(e.starts_with("the script is not valid JSON"), "{e}");
        assert!(parse_script("{\"command\":\"a\"}\n{\"command\":\"b\"}").is_ok(), "json lines still read");
    }
}
