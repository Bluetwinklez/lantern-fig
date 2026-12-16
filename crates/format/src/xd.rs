// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Import of Adobe XD (`.xd`) files (best effort).
//!
//! Adobe publishes no specification of the file. This reader is written from what XD files
//! published under open licences show (the MIT-licensed design files in public repositories,
//! unpacked and read as data) and from the public XD plug-in API reference
//! (developer.adobe.com/xd/uxp/develop/reference: Text, Rectangle, ImageFill, Shadow, Blur,
//! Color, Group, Matrix) for what the values mean. No other implementation was read.
//!
//! An `.xd` file is a ZIP archive. `mimetype` names the project type, `manifest` (JSON) lists the
//! artboards under `artwork` with their bounds (`uxdesign#bounds`) and the folder each one's
//! layers are in (`artwork/<folder>/graphics/graphicContent.agc`, JSON); `pasteboard` holds the
//! layers outside artboards. `resources/graphics/graphicContent.agc` holds what layers refer to
//! by id (gradients, clip paths) and `resources/<uid>` the image files. Layers are `shape` (a
//! `rect`, `circle`, `line` or SVG `path`), `text` and `group`, each with a 2D affine
//! `transform` into its parent's space; an artboard's layers are in document coordinates.
//!
//! The layers map onto the REST API file JSON shape and the REST importer builds the document,
//! as for `.sketch` files, so the import shares its budgets and import report. All artboards land
//! on one page, as frames. Anything not understood is skipped with a warning; malformed input
//! never panics.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use lantern_fig_doc::Document;
use lantern_fig_doc::geom::{Affine, Point, Shape};
use serde_json::{Map, Value, json};

use crate::FormatError;

#[cfg(test)]
mod tests;

/// What `mimetype` starts with in an XD file.
const MIME: &[u8] = b"application/vnd.adobe.sparkler.project";
const MAX_ENTRIES: u64 = 100_000;
/// Most bytes all members read may expand to together, and most one JSON member may.
const MAX_TOTAL: u64 = 1 << 30;
const MAX_JSON: u64 = 256 << 20;
const MAX_NOTES: usize = 100;
/// Longest SVG path data read for one shape.
const MAX_PATH: usize = 4 << 20;
/// Point text is anchored at its first baseline; the import places its top this share of the font
/// size above it. The editor measures the real ascent when fonts are at hand and moves the text by
/// the difference (`lantern_fig_engine`'s XD load).
pub const POINT_ASCENT: f64 = 0.8;

/// Read the `.xd` file `bytes` into a document named `name`, with notes on what was left out.
pub fn import(bytes: &[u8], name: &str) -> Result<(Document, Vec<String>), FormatError> {
    let limits = lantern_zip::Limits { max_entries: MAX_ENTRIES, max_total_bytes: MAX_TOTAL };
    let mut zip = lantern_zip::Archive::open(bytes, limits).map_err(|e| corrupt(format!("not an XD file ({e})")))?;
    if !zip.read("mimetype", 256).ok().flatten().is_some_and(|m| m.starts_with(MIME)) {
        return Err(corrupt("not an XD file (no XD project type in `mimetype`)"));
    }
    let manifest = read_json(&mut zip, "manifest")?.ok_or_else(|| corrupt("the file has no `manifest`"))?;
    let resources = read_json(&mut zip, "resources/graphics/graphicContent.agc").ok().flatten().unwrap_or(Value::Null);
    let max_nodes = crate::fig::layer_budget(bytes.len());
    let mut cx = Cx {
        resources: &resources,
        warnings: Vec::new(),
        seen: BTreeSet::new(),
        ids: 0,
        nodes: 0,
        max_nodes,
        xd_ids: BTreeMap::new(),
        symbols: BTreeMap::new(),
        symbol_states: BTreeMap::new(),
        pending_instances: BTreeMap::new(),
    };
    let artwork = list(&manifest, "children").iter().find(|c| str_of(c, "path") == Some("artwork"));
    let mut layers = Vec::new();
    for entry in artwork.map_or(&[][..], |a| list(a, "children")) {
        let Some(folder) = str_of(entry, "path").filter(|p| is_safe_name(p)) else {
            cx.warn("artboards with an unreadable folder name were skipped");
            continue;
        };
        let agc = match read_json(&mut zip, &format!("artwork/{folder}/graphics/graphicContent.agc")) {
            Ok(Some(agc)) => agc,
            _ => {
                cx.warn("artboards whose layers are missing or damaged were skipped");
                continue;
            }
        };
        if folder == "pasteboard" {
            layers.extend(list(&agc, "children").iter().filter_map(|c| cx.node(c, Affine::IDENTITY)));
        } else {
            layers.extend(cx.artboard(entry, &agc));
        }
    }
    let interactions_json = read_json(&mut zip, "interactions/interactions.json").ok().flatten();
    let (node_interactions, start_id) = match interactions_json.as_ref() {
        Some(ix) => cx.parse_interactions(ix),
        None => (BTreeMap::new(), None),
    };
    cx.finalize_layers(&mut layers, &node_interactions);
    let mut page = json!({"id": "0:1", "name": "Page 1", "type": "CANVAS", "children": layers});
    if let Some(start) = start_id {
        page["prototypeStartNodeID"] = start.into();
    }
    let json = json!({"name": name, "document": {"id": "0:0", "type": "DOCUMENT", "children": [page]}});
    let zip = RefCell::new(zip);
    let image_max = lantern_fig_doc::ImageData::MAX_BYTES;
    let images = |uid: &str| is_safe_name(uid).then(|| zip.borrow_mut().read(&format!("resources/{uid}"), image_max).ok().flatten()).flatten();
    let (doc, more) = crate::rest::import_with_networks_plain(&json, &images, Vec::new(), max_nodes)?;
    let mut warnings = cx.warnings;
    warnings.extend(more);
    Ok((doc, warnings))
}

/// The mapping's state while walking the file.
struct Cx<'a> {
    /// `resources/graphics/graphicContent.agc`: gradients and clip paths by id.
    resources: &'a Value,
    warnings: Vec<String>,
    seen: BTreeSet<String>,
    /// REST ids handed out, and layers mapped so far against the most the file may give.
    ids: u64,
    nodes: usize,
    max_nodes: usize,
    /// XD layer/artboard id or guid → REST id (for prototype links).
    xd_ids: BTreeMap<String, String>,
    /// XD symbol master guid → REST id of the default `COMPONENT`.
    symbols: BTreeMap<String, String>,
    /// `(symbol_guid, state_id)` → REST id of the state `COMPONENT`.
    symbol_states: BTreeMap<(String, String), String>,
    /// Instance REST id → `(sync_source_guid, optional_state_id)` resolved after all layers are walked.
    pending_instances: BTreeMap<String, (String, Option<String>)>,
}

impl Cx<'_> {
    fn warn(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if self.seen.len() <= MAX_NOTES && self.seen.insert(msg.clone()) {
            self.warnings.push(if self.seen.len() > MAX_NOTES { "more notes were left out".into() } else { msg });
        }
    }

    fn id(&mut self) -> String {
        self.ids += 1;
        format!("1:{}", self.ids)
    }

    /// The frame of an artboard: its bounds from the manifest entry, its layers from `agc`.
    fn artboard(&mut self, entry: &Value, agc: &Value) -> Option<Value> {
        let board = list(agc, "children").iter().find(|c| str_of(c, "type") == Some("artboard"))?;
        let bounds = entry.get("uxdesign#bounds").or_else(|| {
            let id = board.get("artboard").and_then(|a| str_of(a, "ref"))?;
            self.resources.get("artboards")?.get(id)
        });
        let Some((x, y, w, h)) = bounds.and_then(|b| Some((num(b, "x")?, num(b, "y")?, num(b, "width")?, num(b, "height")?))) else {
            self.warn("artboards without bounds were skipped");
            return None;
        };
        // An artboard's layers are in document coordinates; the frame's children are in its own.
        let inside = Affine::translate((-x, -y));
        let kids = board.get("artboard").map_or(&[][..], |a| list(a, "children"));
        let children: Vec<Value> = kids.iter().filter_map(|c| self.node(c, inside)).collect();
        let rest_id = self.id();
        for key in [str_of(entry, "id"), str_of(board, "id"), board.get("artboard").and_then(|a| str_of(a, "ref"))]
            .into_iter()
            .flatten()
        {
            self.xd_ids.entry(key.to_string()).or_insert_with(|| rest_id.clone());
        }
        let style = board.get("style");
        Some(json!({
            "id": rest_id,
            "name": str_of(entry, "name").unwrap_or("Artboard"),
            "type": "FRAME",
            "relativeTransform": rows(Affine::translate((x, y))),
            "size": {"x": w, "y": h},
            "fills": style.and_then(|s| s.get("fill")).and_then(|f| self.paint(f)).into_iter().collect::<Vec<_>>(),
            "clipsContent": true,
            "children": children,
        }))
    }

    /// One layer, with `parent` taking its parent's space to the enclosing frame's. (Nesting is
    /// bounded by the JSON reader's own depth limit: clip paths add only shapes.)
    fn node(&mut self, j: &Value, parent: Affine) -> Option<Value> {
        if self.nodes >= self.max_nodes {
            self.warn("the file has more layers than the import handles; the rest were skipped");
            return None;
        }
        self.nodes += 1;
        let m = parent * transform(j.get("transform"));
        let rest_id = self.id();
        let mut out = match str_of(j, "type")? {
            "shape" => self.shape(j, m)?,
            "text" => self.text(j, m)?,
            "group" | "syncRef" => self.group_or_symbol(j, m, &rest_id)?,
            other => {
                self.warn(format!("{} layers are not supported and were skipped", clip(other)));
                return None;
            }
        };
        let style = j.get("style");
        out.insert("id".into(), rest_id.clone().into());
        for key in [str_of(j, "id"), str_of(j, "guid")].into_iter().flatten() {
            self.xd_ids.entry(key.to_string()).or_insert_with(|| rest_id.clone());
        }
        if let Some(n) = str_of(j, "name") {
            out.insert("name".into(), clip(n).into());
        }
        if let Some(o) = style.and_then(|s| num(s, "opacity")) {
            out.insert("opacity".into(), o.clamp(0.0, 1.0).into());
        }
        if j.get("visible").and_then(Value::as_bool) == Some(false) {
            out.insert("visible".into(), false.into());
        }
        self.effects(style, &mut out);
        Some(Value::Object(out))
    }

    fn shape(&mut self, j: &Value, m: Affine) -> Option<Map<String, Value>> {
        let s = j.get("shape")?;
        let mut out = match str_of(s, "type")? {
            "rect" => {
                let (x, y) = (num(s, "x").unwrap_or(0.0), num(s, "y").unwrap_or(0.0));
                let mut o = placed("RECTANGLE", m * Affine::translate((x, y)), num(s, "width")?, num(s, "height")?);
                // The radii are top left, top right, bottom right, bottom left, as REST lists them.
                match s.get("r") {
                    Some(Value::Array(r)) if r.len() == 4 => {
                        o.insert("rectangleCornerRadii".into(), r.iter().map(|v| v.as_f64().unwrap_or(0.0).max(0.0)).collect::<Vec<_>>().into());
                    }
                    Some(r) if r.is_number() => {
                        o.insert("cornerRadius".into(), r.clone());
                    }
                    _ => {}
                }
                o
            }
            "circle" => {
                let r = num(s, "r")?.max(0.0);
                let (cx, cy) = (num(s, "cx").unwrap_or(r), num(s, "cy").unwrap_or(r));
                placed("ELLIPSE", m * Affine::translate((cx - r, cy - r)), 2.0 * r, 2.0 * r)
            }
            "line" => {
                let p = |k: &str| num(s, k).unwrap_or(0.0);
                self.vector(&format!("M{} {}L{} {}", p("x1"), p("y1"), p("x2"), p("y2")), m)?
            }
            "path" => self.vector(str_of(s, "path")?, m)?,
            other => {
                self.warn(format!("{} shapes are not supported and were skipped", clip(other)));
                return None;
            }
        };
        self.paints(j.get("style"), &mut out);
        Some(out)
    }

    /// A vector layer from SVG path data in the layer's space, its box fitted to the path.
    fn vector(&mut self, d: &str, m: Affine) -> Option<Map<String, Value>> {
        let path = (d.len() <= MAX_PATH).then(|| lantern_fig_doc::geom::svg_path(d).ok()).flatten();
        let Some(mut path) = path.filter(|p| !p.elements().is_empty()) else {
            self.warn("shapes with invalid or oversized path data were skipped");
            return None;
        };
        let b = path.bounding_box();
        if ![b.x0, b.y0, b.x1, b.y1].iter().all(|v| v.is_finite()) {
            self.warn("shapes with invalid or oversized path data were skipped");
            return None;
        }
        path.apply_affine(Affine::translate((-b.x0, -b.y0)));
        let mut o = placed("VECTOR", m * Affine::translate((b.x0, b.y0)), b.width(), b.height());
        o.insert("fillGeometry".into(), json!([{"path": path.to_svg(), "windingRule": "NONZERO"}]));
        Some(o)
    }

    /// A group, symbol master (`COMPONENT` / `COMPONENT_SET`), or symbol instance (`INSTANCE`).
    fn group_or_symbol(&mut self, j: &Value, m: Affine, rest_id: &str) -> Option<Map<String, Value>> {
        let ux = j.get("meta").and_then(|meta| meta.get("ux"));
        let sync_guid = str_of(j, "syncSourceGuid")
            .or_else(|| j.get("syncRef").and_then(|s| str_of(s, "guid")))
            .or_else(|| ux.and_then(|u| str_of(u, "syncSourceGuid")));
        let symbol_id = ux.and_then(|u| str_of(u, "symbolId"));
        let is_master = ux.and_then(|u| u.get("master")).and_then(Value::as_bool) == Some(true)
            || (symbol_id.is_some() && sync_guid.is_none());
        if is_master {
            let master_key = symbol_id.or_else(|| str_of(j, "guid")).or_else(|| str_of(j, "id"));
            return self.symbol_master(j, m, rest_id, master_key);
        }
        if let Some(source) = sync_guid {
            let state_id = ux.and_then(|u| str_of(u, "stateId")).or_else(|| str_of(j, "stateId")).map(str::to_string);
            return self.symbol_instance(j, m, rest_id, source, state_id);
        }
        self.group(j, m)
    }

    /// A symbol master: a single `COMPONENT`, or a `COMPONENT_SET` when it defines extra states.
    fn symbol_master(&mut self, j: &Value, m: Affine, rest_id: &str, master_key: Option<&str>) -> Option<Map<String, Value>> {
        let kids = symbol_children(j);
        let default_children: Vec<Value> = kids.iter().filter_map(|c| self.node(c, Affine::IDENTITY)).collect();
        let (w, h) = frame_size(j, &default_children);
        let states = j.get("meta").and_then(|meta| meta.get("ux")).map_or(&[][..], |u| list(u, "states"));
        if states.is_empty() {
            if let Some(key) = master_key {
                self.symbols.entry(key.to_string()).or_insert_with(|| rest_id.to_string());
            }
            let mut o = placed("COMPONENT", m, w, h);
            o.insert("children".into(), default_children.into());
            return Some(o);
        }
        let default_id = self.id();
        if let Some(key) = master_key {
            self.symbols.entry(key.to_string()).or_insert_with(|| default_id.clone());
        }
        let mut variants = Vec::with_capacity(states.len() + 1);
        let mut def_var = placed("COMPONENT", Affine::IDENTITY, w, h);
        def_var.insert("id".into(), default_id.into());
        def_var.insert("name".into(), "State=Default".into());
        def_var.insert("children".into(), default_children.into());
        variants.push(Value::Object(def_var));
        let mut x_cursor = w + 24.0;
        let mut max_h = h;
        for (idx, st) in states.iter().enumerate() {
            let st_kids = symbol_children(st);
            let st_children: Vec<Value> = st_kids.iter().filter_map(|c| self.node(c, Affine::IDENTITY)).collect();
            let (sw, sh) = frame_size(st, &st_children);
            let (sw, sh) = (if sw > 0.0 { sw } else { w }, if sh > 0.0 { sh } else { h });
            let st_rest_id = self.id();
            let st_name = str_of(st, "name").filter(|s| !s.trim().is_empty()).map(clip).unwrap_or_else(|| format!("State {}", idx + 1));
            if let (Some(key), Some(sid)) = (master_key, str_of(st, "id").or_else(|| str_of(st, "stateId"))) {
                self.symbol_states.insert((key.to_string(), sid.to_string()), st_rest_id.clone());
            }
            let mut v = placed("COMPONENT", Affine::translate((x_cursor, 0.0)), sw, sh);
            v.insert("id".into(), st_rest_id.into());
            v.insert("name".into(), format!("State={st_name}").into());
            v.insert("children".into(), st_children.into());
            variants.push(Value::Object(v));
            x_cursor += sw + 24.0;
            max_h = max_h.max(sh);
        }
        let mut set = placed("COMPONENT_SET", m, (x_cursor - 24.0).max(w), max_h);
        set.insert("children".into(), variants.into());
        Some(set)
    }

    /// A symbol instance referencing `source` (and optional `state_id`), resolved in `finalize_layers`.
    fn symbol_instance(&mut self, j: &Value, m: Affine, rest_id: &str, source: &str, state_id: Option<String>) -> Option<Map<String, Value>> {
        let kids = symbol_children(j);
        let children: Vec<Value> = kids.iter().filter_map(|c| self.node(c, Affine::IDENTITY)).collect();
        let (w, h) = frame_size(j, &children);
        self.pending_instances.insert(rest_id.to_string(), (source.to_string(), state_id));
        let mut o = placed("INSTANCE", m, w, h);
        o.insert("children".into(), children.into());
        Some(o)
    }

    fn group(&mut self, j: &Value, m: Affine) -> Option<Map<String, Value>> {
        let kids = j.get("group").map_or(&[][..], |g| list(g, "children"));
        let mut children: Vec<Value> = kids.iter().filter_map(|c| self.node(c, m)).collect();
        // A clip path masks the group: the mask goes first, under the layers it shows.
        let clip_ref = j.get("style").and_then(|s| s.get("clipPath")).and_then(|c| str_of(c, "ref"));
        if let Some(r) = clip_ref {
            let resources = self.resources;
            let shapes = resources.get("resources").and_then(|r| r.get("clipPaths")).and_then(|c| c.get(r)).map_or(&[][..], |c| list(c, "children"));
            // Only plain shapes clip, so a clip path naming itself (or another one) can't recurse.
            if shapes.iter().any(|s| str_of(s, "type") != Some("shape")) {
                self.warn("clip paths made of anything but shapes were skipped");
            }
            let masks: Vec<Value> = shapes
                .iter()
                .filter(|s| str_of(s, "type") == Some("shape"))
                .filter_map(|s| self.node(s, m))
                .map(|mut s| {
                    // Only the outline clips: opaque, whatever the clip shape's own fill.
                    s["isMask"] = true.into();
                    s["name"] = "Clip".into();
                    s["fills"] = json!([{"type": "SOLID", "color": {"r": 0, "g": 0, "b": 0, "a": 1}}]);
                    s
                })
                .collect();
            if masks.is_empty() {
                self.warn("clipped groups whose clip shape is missing show unclipped");
            }
            children.splice(0..0, masks);
        }
        if children.is_empty() {
            return None;
        }
        let mut o = placed("GROUP", m, 0.0, 0.0);
        o.insert("children".into(), children.into());
        Some(o)
    }

    fn text(&mut self, j: &Value, m: Affine) -> Option<Map<String, Value>> {
        let t = j.get("text")?;
        let raw = str_of(t, "rawText").unwrap_or("");
        // The last paragraph ends with a line break the text doesn't show.
        let characters = raw.strip_suffix('\n').unwrap_or(raw);
        let style = j.get("style");
        let font = style.and_then(|s| s.get("font"));
        let attrs = style.and_then(|s| s.get("textAttributes"));
        let size = font.and_then(|f| num(f, "size")).filter(|s| *s > 0.0).unwrap_or(12.0);
        let align = match attrs.and_then(|a| str_of(a, "paragraphAlign")) {
            Some("center") => "CENTER",
            Some("right") => "RIGHT",
            _ => "LEFT",
        };
        let frame = t.get("frame");
        let area = frame.and_then(|f| Some((num(f, "width")?, num(f, "height")?)));
        let (at, w, h, resize) = match area {
            Some((w, h)) => (m, w, h, "NONE"),
            None => {
                // Point text: the origin is the first baseline at the aligned edge. Its width is
                // what centred and right-aligned lines start left of that edge.
                let lines: Vec<&Value> = list(t, "paragraphs").iter().flat_map(|p| list(p, "lines")).collect();
                let start = lines.iter().filter_map(|l| l.get(0)).filter_map(|s| num(s, "x")).fold(0.0_f64, f64::min);
                let baseline = lines.first().and_then(|l| l.get(0)).and_then(|s| num(s, "y")).unwrap_or(0.0);
                let guess = characters.lines().map(|l| l.chars().count()).max().unwrap_or(0) as f64 * size * 0.55;
                let w = match align {
                    "CENTER" if start < 0.0 => -2.0 * start,
                    "RIGHT" if start < 0.0 => -start,
                    _ => guess,
                }
                .max(1.0);
                let left = match align {
                    "CENTER" => -w / 2.0,
                    "RIGHT" => -w,
                    _ => 0.0,
                };
                let h = lines.len().max(1) as f64 * size * 1.2;
                (m * Affine::translate((left, baseline - POINT_ASCENT * size)), w, h, "WIDTH_AND_HEIGHT")
            }
        };
        let mut s = Map::new();
        if let Some(f) = font {
            for (from, to) in [("family", "fontFamily"), ("postscriptName", "fontPostScriptName"), ("style", "fontStyle")] {
                if let Some(v) = str_of(f, from) {
                    s.insert(to.into(), clip(v).into());
                }
            }
        }
        s.insert("fontSize".into(), size.into());
        s.insert("textAlignHorizontal".into(), align.into());
        s.insert("textAutoResize".into(), resize.into());
        // Character spacing is in thousandths of the font size.
        if let Some(ls) = attrs.and_then(|a| num(a, "letterSpacing")) {
            s.insert("letterSpacing".into(), (ls * size / 1000.0).into());
        }
        // Distance between baselines in pixels; 0 is the font's own.
        if let Some(lh) = attrs.and_then(|a| num(a, "lineHeight")).filter(|l| *l > 0.0) {
            s.insert("lineHeightPx".into(), lh.into());
            s.insert("lineHeightUnit".into(), "PIXELS".into());
        }
        let mut o = placed("TEXT", at, w, h);
        o.insert("characters".into(), characters.into());
        o.insert("style".into(), Value::Object(s));
        let ranges = j.get("meta").and_then(|m| m.get("ux")).map_or(&[][..], |u| list(u, "rangedStyles"));
        if !ranges.is_empty() {
            self.ranges(ranges, characters, size, &mut o);
        }
        self.paints(style, &mut o);
        Some(o)
    }

    /// Styled ranges of a text, as per-character style overrides (ranges count UTF-16 units).
    fn ranges(&mut self, ranges: &[Value], characters: &str, base_size: f64, o: &mut Map<String, Value>) {
        let units = characters.encode_utf16().count();
        let mut per_unit: Vec<u64> = Vec::with_capacity(units);
        let mut table = Map::new();
        for (i, r) in ranges.iter().enumerate() {
            let len = r.get("length").and_then(Value::as_u64).and_then(|l| usize::try_from(l).ok()).unwrap_or(0);
            let take = len.min(units - per_unit.len());
            let key = i as u64 + 1;
            per_unit.extend(std::iter::repeat_n(key, take));
            let mut s = Map::new();
            for (from, to) in [("fontFamily", "fontFamily"), ("fontStyle", "fontStyle"), ("postscriptName", "fontPostScriptName")] {
                if let Some(v) = str_of(r, from) {
                    s.insert(to.into(), clip(v).into());
                }
            }
            let size = num(r, "fontSize").filter(|s| *s > 0.0);
            if let Some(size) = size {
                s.insert("fontSize".into(), size.into());
            }
            if let Some(cs) = num(r, "charSpacing") {
                s.insert("letterSpacing".into(), (cs * size.unwrap_or(base_size) / 1000.0).into());
            }
            if let Some(argb) = r.get("fill").and_then(|f| f.get("value")).and_then(Value::as_u64) {
                s.insert("fills".into(), json!([{"type": "SOLID", "color": argb_color(argb)}]));
            }
            if r.get("underline").and_then(Value::as_bool) == Some(true) {
                s.insert("textDecoration".into(), "UNDERLINE".into());
            } else if r.get("strikethrough").and_then(Value::as_bool) == Some(true) {
                s.insert("textDecoration".into(), "STRIKETHROUGH".into());
            }
            table.insert(key.to_string(), Value::Object(s));
            if per_unit.len() == units {
                break;
            }
        }
        o.insert("characterStyleOverrides".into(), per_unit.into());
        o.insert("styleOverrideTable".into(), Value::Object(table));
    }

    /// The layer's fill and stroke.
    fn paints(&mut self, style: Option<&Value>, o: &mut Map<String, Value>) {
        let fill = style.and_then(|s| s.get("fill")).and_then(|f| self.paint(f));
        o.insert("fills".into(), fill.into_iter().collect::<Vec<_>>().into());
        let stroke = style.and_then(|s| s.get("stroke"));
        if let Some(p) = stroke.and_then(|s| self.paint(s)) {
            let s = stroke.unwrap_or(&Value::Null);
            o.insert("strokes".into(), json!([p]));
            o.insert("strokeWeight".into(), num(s, "width").unwrap_or(1.0).max(0.0).into());
            let align = match str_of(s, "align") {
                Some("inside") => "INSIDE",
                Some("outside") => "OUTSIDE",
                _ => "CENTER",
            };
            o.insert("strokeAlign".into(), align.into());
        }
    }

    fn paint(&mut self, p: &Value) -> Option<Value> {
        match str_of(p, "type")? {
            "none" => None,
            "solid" => Some(json!({"type": "SOLID", "color": color(p.get("color")?)})),
            "gradient" => {
                let g = p.get("gradient")?;
                let def = str_of(g, "ref").and_then(|r| self.resources.get("resources")?.get("gradients")?.get(r));
                let kind = def.and_then(|d| str_of(d, "type"));
                let stops: Vec<Value> = def
                    .map_or(&[][..], |d| list(d, "stops"))
                    .iter()
                    .filter_map(|s| Some(json!({"position": num(s, "offset")?.clamp(0.0, 1.0), "color": color(s.get("color")?)})))
                    .collect();
                match kind {
                    Some("linear") => {
                        // The ends are shares of the layer's box, as REST handles are.
                        let at = |x: &str, y: &str| json!({"x": num(g, x).unwrap_or(0.0), "y": num(g, y).unwrap_or(0.0)});
                        Some(json!({"type": "GRADIENT_LINEAR", "gradientHandlePositions": [at("x1", "y1"), at("x2", "y2")], "gradientStops": stops}))
                    }
                    Some("radial") => {
                        let cx = num(g, "cx").unwrap_or(0.5);
                        let cy = num(g, "cy").unwrap_or(0.5);
                        let r = num(g, "r").unwrap_or(0.5).max(0.0);
                        let gt = transform(g.get("gradientTransform"));
                        let pt = |x: f64, y: f64| {
                            let p = gt * Point::new(x, y);
                            json!({"x": p.x, "y": p.y})
                        };
                        Some(json!({
                            "type": "GRADIENT_RADIAL",
                            "gradientHandlePositions": [pt(cx, cy), pt(cx + r, cy), pt(cx, cy + r)],
                            "gradientStops": stops,
                        }))
                    }
                    _ => {
                        self.warn("gradients other than linear or radial ones were skipped");
                        None
                    }
                }
            }
            "pattern" => {
                let uid = p.get("pattern").and_then(|p| p.get("meta")).and_then(|m| m.get("ux")).and_then(|u| str_of(u, "uid"));
                let Some(uid) = uid.filter(|u| is_safe_name(u)) else {
                    self.warn("image fills without an image in the file were skipped");
                    return None;
                };
                Some(json!({"type": "IMAGE", "imageRef": uid, "scaleMode": "FILL"}))
            }
            other => {
                self.warn(format!("{} fills are not supported and were skipped", clip(other)));
                None
            }
        }
    }

    /// The layer's shadows and blurs (a background blur's fill opacity scales the fills).
    fn effects(&mut self, style: Option<&Value>, o: &mut Map<String, Value>) {
        let mut out = Vec::new();
        for f in style.map_or(&[][..], |s| list(s, "filters")) {
            let params = f.get("params").unwrap_or(&Value::Null);
            match str_of(f, "type") {
                Some("dropShadow") => out.extend(list(params, "dropShadows").iter().map(|d| {
                    json!({
                        "type": "DROP_SHADOW",
                        "offset": {"x": num(d, "dx").unwrap_or(0.0), "y": num(d, "dy").unwrap_or(0.0)},
                        "radius": num(d, "r").unwrap_or(0.0).max(0.0),
                        "color": d.get("color").map_or_else(|| json!({"r": 0, "g": 0, "b": 0, "a": 0.25}), color),
                    })
                })),
                Some("uxdesign#blur") => {
                    let background = params.get("backgroundEffect").and_then(Value::as_bool) == Some(true);
                    if background {
                        if num(params, "brightnessAmount").unwrap_or(0.0) != 0.0 {
                            self.warn("background blur brightness was not imported");
                        }
                        let opacity = num(params, "fillOpacity").unwrap_or(1.0).clamp(0.0, 1.0);
                        for fill in o.get_mut("fills").and_then(Value::as_array_mut).into_iter().flatten() {
                            fill["opacity"] = opacity.into();
                        }
                    }
                    let kind = if background { "BACKGROUND_BLUR" } else { "LAYER_BLUR" };
                    out.push(json!({"type": kind, "radius": num(params, "blurAmount").unwrap_or(0.0).max(0.0)}));
                }
                Some(other) => self.warn(format!("{} effects are not supported and were skipped", clip(other))),
                None => {}
            }
        }
        if !out.is_empty() {
            o.insert("effects".into(), out.into());
        }
    }

    /// Parse `interactions/interactions.json` into a map of `source_rest_id -> REST interactions`
    /// and an optional prototype starting artboard REST id.
    fn parse_interactions(&mut self, ix: &Value) -> (BTreeMap<String, Vec<Value>>, Option<String>) {
        let mut by_rest: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let start = str_of(ix, "startArtboardId")
            .or_else(|| str_of(ix, "homeArtboardId"))
            .and_then(|id| self.xd_ids.get(id))
            .cloned();
        let Some(map) = ix.get("interactions").and_then(Value::as_object) else {
            return (by_rest, start);
        };
        for (src_xd, raw) in map {
            let Some(src_rest) = self.xd_ids.get(src_xd).cloned() else { continue };
            let items: &[Value] = match raw {
                Value::Array(arr) => arr.as_slice(),
                Value::Object(_) => std::slice::from_ref(raw),
                _ => continue,
            };
            let mapped: Vec<Value> = items.iter().filter_map(|it| self.map_interaction(it)).collect();
            if !mapped.is_empty() {
                by_rest.entry(src_rest).or_default().extend(mapped);
            }
        }
        (by_rest, start)
    }

    fn map_interaction(&mut self, it: &Value) -> Option<Value> {
        let trigger = xd_trigger(it.get("trigger")?)?;
        let actions: Vec<Value> = list(it, "actions").iter().filter_map(|a| self.xd_action(a)).collect();
        if actions.is_empty() {
            return None;
        }
        Some(json!({"trigger": trigger, "actions": actions}))
    }

    fn xd_action(&mut self, a: &Value) -> Option<Value> {
        match str_of(a, "type")? {
            "goBack" | "previousArtboard" => Some(json!({"type": "BACK"})),
            "openUrl" => {
                let url = str_of(a, "url").filter(|u| !u.trim().is_empty())?;
                Some(json!({"type": "URL", "url": url, "openInNewTab": true}))
            }
            kind @ ("goToArtboard" | "overlay" | "scrollTo") => {
                let dest_xd = str_of(a, "destination").or_else(|| str_of(a, "destinationId"))?;
                let dest_rest = self.xd_ids.get(dest_xd)?;
                let nav = match kind {
                    "overlay" => "OVERLAY",
                    "scrollTo" => "SCROLL_TO",
                    _ => "NAVIGATE",
                };
                let mut obj = Map::new();
                obj.insert("type".into(), "NODE".into());
                obj.insert("destinationId".into(), dest_rest.clone().into());
                obj.insert("navigation".into(), nav.into());
                if a.get("preserveScrollPosition").and_then(Value::as_bool) == Some(true) {
                    obj.insert("preserveScrollPosition".into(), true.into());
                }
                if let Some(tr) = a.get("transition").and_then(xd_transition) {
                    obj.insert("transition".into(), tr);
                }
                Some(Value::Object(obj))
            }
            _ => None,
        }
    }

    /// Resolve deferred instance `componentId` links and attach parsed prototype interactions.
    fn finalize_layers(&self, layers: &mut [Value], interactions: &BTreeMap<String, Vec<Value>>) {
        let mut stack: Vec<&mut Value> = layers.iter_mut().collect();
        while let Some(node) = stack.pop() {
            let Some(obj) = node.as_object_mut() else { continue };
            if let Some(rest_id) = obj.get("id").and_then(Value::as_str).map(str::to_string) {
                if let Some((src_guid, state_id)) = self.pending_instances.get(&rest_id) {
                    let target = state_id
                        .as_ref()
                        .and_then(|sid| self.symbol_states.get(&(src_guid.clone(), sid.clone())))
                        .or_else(|| self.symbols.get(src_guid));
                    if let Some(comp_id) = target {
                        obj.insert("componentId".into(), comp_id.clone().into());
                    }
                }
                if let Some(ixs) = interactions.get(&rest_id) {
                    obj.insert("interactions".into(), Value::Array(ixs.clone()));
                }
            }
            if let Some(Value::Array(kids)) = obj.get_mut("children") {
                stack.extend(kids.iter_mut());
            }
        }
    }
}

/// Children of a symbol master, state, or instance node.
fn symbol_children(j: &Value) -> &[Value] {
    let g = j.get("group").map(|g| list(g, "children")).unwrap_or(&[]);
    if !g.is_empty() {
        return g;
    }
    let s = j.get("syncRef").map(|s| list(s, "children")).unwrap_or(&[]);
    if !s.is_empty() { s } else { list(j, "children") }
}

/// Dimensions of a component/instance frame: explicit bounds if present, else child extent.
fn frame_size(j: &Value, children: &[Value]) -> (f64, f64) {
    let bounds = j.get("uxdesign#bounds").or_else(|| j.get("meta").and_then(|m| m.get("ux")).and_then(|u| u.get("bounds")));
    if let Some((w, h)) = bounds.and_then(|b| Some((num(b, "width")?, num(b, "height")?))) {
        return (w.max(0.0), h.max(0.0));
    }
    let mut max_x = 0.0_f64;
    let mut max_y = 0.0_f64;
    for ch in children {
        let tx = ch.get("relativeTransform").and_then(|t| t.get(0)).and_then(|r| r.get(2)).and_then(Value::as_f64).unwrap_or(0.0);
        let ty = ch.get("relativeTransform").and_then(|t| t.get(1)).and_then(|r| r.get(2)).and_then(Value::as_f64).unwrap_or(0.0);
        let cw = ch.get("size").and_then(|s| num(s, "x")).unwrap_or(0.0);
        let ch_h = ch.get("size").and_then(|s| num(s, "y")).unwrap_or(0.0);
        if (tx + cw).is_finite() {
            max_x = max_x.max(tx + cw);
        }
        if (ty + ch_h).is_finite() {
            max_y = max_y.max(ty + ch_h);
        }
    }
    (max_x.max(0.0), max_y.max(0.0))
}

fn xd_trigger(t: &Value) -> Option<Value> {
    match str_of(t, "type")? {
        "tap" | "click" => Some(json!({"type": "ON_CLICK"})),
        "drag" => Some(json!({"type": "ON_DRAG"})),
        "hover" => Some(json!({"type": "ON_HOVER"})),
        "time" => {
            let ms = (num(t, "delay").unwrap_or(0.0).max(0.0) * 1000.0).min(60_000.0);
            Some(json!({"type": "AFTER_TIMEOUT", "timeout": ms}))
        }
        _ => None,
    }
}

fn xd_transition(t: &Value) -> Option<Value> {
    let (ty, dir) = match str_of(t, "type")? {
        "none" => return None,
        "dissolve" => ("DISSOLVE", None),
        "autoAnimate" => ("SMART_ANIMATE", None),
        "slideLeft" => ("SLIDE_IN", Some("LEFT")),
        "slideRight" => ("SLIDE_IN", Some("RIGHT")),
        "slideUp" => ("SLIDE_IN", Some("TOP")),
        "slideDown" => ("SLIDE_IN", Some("BOTTOM")),
        "pushLeft" => ("PUSH", Some("LEFT")),
        "pushRight" => ("PUSH", Some("RIGHT")),
        "pushUp" => ("PUSH", Some("TOP")),
        "pushDown" => ("PUSH", Some("BOTTOM")),
        _ => return None,
    };
    let ms = (num(t, "duration").unwrap_or(0.3).max(0.0) * 1000.0).min(60_000.0);
    let easing = match str_of(t, "easing") {
        Some("linear") => "LINEAR",
        Some("ease-in") => "EASE_IN",
        Some("ease-in-out") => "EASE_IN_AND_OUT",
        Some("bounce") => "BOUNCY",
        Some("snap") => "QUICK",
        Some("windup") => "EASE_OUT_BACK",
        _ => "EASE_OUT",
    };
    let mut obj = Map::new();
    obj.insert("type".into(), ty.into());
    obj.insert("duration".into(), ms.into());
    obj.insert("easing".into(), json!({"type": easing}));
    if let Some(d) = dir {
        obj.insert("direction".into(), d.into());
    }
    Some(Value::Object(obj))
}

/// A REST layer of type `ty` at `at` (into the enclosing frame) with size `w` × `h`.
fn placed(ty: &str, at: Affine, w: f64, h: f64) -> Map<String, Value> {
    let mut o = Map::new();
    o.insert("type".into(), ty.into());
    o.insert("relativeTransform".into(), rows(at));
    o.insert("size".into(), json!({"x": w.max(0.0), "y": h.max(0.0)}));
    o
}

/// REST's `[[a, c, e], [b, d, f]]`.
fn rows(t: Affine) -> Value {
    let [a, b, c, d, e, f] = t.as_coeffs();
    json!([[a, c, e], [b, d, f]])
}

/// An XD `{a, b, c, d, tx, ty}` matrix; anything missing or not finite reads as no transform.
fn transform(t: Option<&Value>) -> Affine {
    let Some(t) = t else { return Affine::IDENTITY };
    let k = |key: &str, default: f64| t.get(key).map_or(Some(default), |v| v.as_f64().filter(|x| x.is_finite()));
    match (k("a", 1.0), k("b", 0.0), k("c", 0.0), k("d", 1.0), k("tx", 0.0), k("ty", 0.0)) {
        (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) => Affine::new([a, b, c, d, e, f]),
        _ => Affine::IDENTITY,
    }
}

/// An XD colour (`{mode, value: {r, g, b}, alpha?}`, channels 0–255) as a REST colour.
fn color(c: &Value) -> Value {
    let v = c.get("value").unwrap_or(&Value::Null);
    let ch = |k: &str| (num(v, k).unwrap_or(0.0) / 255.0).clamp(0.0, 1.0);
    json!({"r": ch("r"), "g": ch("g"), "b": ch("b"), "a": num(c, "alpha").unwrap_or(1.0).clamp(0.0, 1.0)})
}

/// A colour packed as an ARGB integer (alpha in the high byte).
fn argb_color(v: u64) -> Value {
    let ch = |shift: u32| ((v >> shift) & 0xff) as f64 / 255.0;
    json!({"r": ch(16), "g": ch(8), "b": ch(0), "a": ch(24)})
}

fn read_json(zip: &mut lantern_zip::Archive<'_>, name: &str) -> Result<Option<Value>, FormatError> {
    let Some(bytes) = zip.read(name, MAX_JSON).map_err(|e| corrupt(e.to_string()))? else { return Ok(None) };
    serde_json::from_slice(&bytes).map(Some).map_err(|e| corrupt(format!("{name}: {e}")))
}

/// A member or folder name made only of letters, digits, `-` and `_` (no path of its own).
fn is_safe_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn corrupt(msg: impl Into<String>) -> FormatError {
    FormatError::Corrupt(msg.into())
}

fn list<'v>(v: &'v Value, key: &str) -> &'v [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn str_of<'v>(v: &'v Value, key: &str) -> Option<&'v str> {
    v.get(key).and_then(Value::as_str)
}

fn num(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// Names and kinds from the file, cut to a length a note or layer name can hold.
fn clip(s: &str) -> String {
    s.chars().take(200).collect()
}
