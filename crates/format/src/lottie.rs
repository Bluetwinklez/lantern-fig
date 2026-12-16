// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Pure-Rust bounded Lottie (`v5.x` JSON and `.lottie` dotLottie ZIP) parser and frame evaluator.
//!
//! Evaluates animated properties (cubic-bezier keyframes, hold keyframes, transforms, shape layers,
//! rectangles, ellipses, polystars, bezier paths, fills, strokes, trim paths, masks, solid layers,
//! and precompositions) at a requested frame (defaulting to the animation's in-point `ip`) and
//! builds editable Lantern Fig vector layers.

use std::collections::{BTreeMap, BTreeSet};

use lantern_fig_doc::color::{Color, Paint};
use lantern_fig_doc::geom::kurbo::{CubicBez, Line, ParamCurve, ParamCurveArclen, PathEl};
use lantern_fig_doc::geom::{Affine, BezPath, Point, Shape};
use lantern_fig_doc::{Document, Node, NodeId, NodeKind, StrokeCap, StrokeJoin, VectorNetwork};
use serde_json::Value;

use crate::FormatError;

const MAX_ZIP_ENTRIES: u64 = 4_096;
const MAX_ZIP_TOTAL: u64 = 128 << 20;
const MAX_JSON: u64 = 32 << 20;
const MAX_LAYERS: usize = 2_000;
const MAX_KEYFRAMES: usize = 10_000;
const MAX_VERTICES: usize = 50_000;
const MAX_DEPTH: usize = 32;
const MAX_NOTES: usize = 64;
const MAX_DIM: f64 = 100_000.0;

/// Quick check whether `bytes` looks like a Lottie JSON animation (not a REST or `.figcraft` JSON).
pub fn looks_like_lottie(bytes: &[u8]) -> bool {
    let Some(start) = bytes.iter().position(|b| !b.is_ascii_whitespace()) else { return false };
    if bytes.get(start) != Some(&b'{') {
        return false;
    }
    let Ok(src) = std::str::from_utf8(bytes) else { return false };
    if src.contains("\"document\"") || src.contains("\"format\"") {
        return false;
    }
    src.contains("\"layers\"") && (src.contains("\"fr\"") || src.contains("\"ip\""))
}

/// Try importing `bytes` as a Lottie JSON animation; returns `None` if it is not Lottie JSON.
pub fn try_import(bytes: &[u8], name: &str) -> Option<Result<(Document, Vec<String>), FormatError>> {
    if !looks_like_lottie(bytes) {
        return None;
    }
    let v: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(_) => return None,
    };
    if !is_lottie_value(&v) {
        return None;
    }
    let ip = num(&v, "ip").unwrap_or(0.0);
    Some(evaluate_frame(&v, ip, name))
}

fn is_lottie_value(v: &Value) -> bool {
    v.get("layers").and_then(Value::as_array).is_some()
        && num(v, "w").is_some()
        && num(v, "h").is_some()
        && v.get("document").is_none()
}

/// Import a Lottie `.json` or `.lottie` (dotLottie ZIP) file at its in-point frame.
pub fn import(bytes: &[u8], name: &str) -> Result<(Document, Vec<String>), FormatError> {
    let json = if bytes.starts_with(b"PK\x03\x04") {
        read_dotlottie(bytes)?
    } else {
        if bytes.len() as u64 > MAX_JSON {
            return Err(FormatError::Corrupt("Lottie JSON exceeds size limit".into()));
        }
        serde_json::from_slice(bytes).map_err(|e| FormatError::Corrupt(format!("invalid Lottie JSON: {e}")))?
    };
    if !is_lottie_value(&json) {
        return Err(FormatError::Corrupt("not a Lottie v5 animation (missing `w`, `h`, or `layers`)".into()));
    }
    let ip = num(&json, "ip").unwrap_or(0.0);
    evaluate_frame(&json, ip, name)
}

fn read_dotlottie(bytes: &[u8]) -> Result<Value, FormatError> {
    let limits = lantern_zip::Limits { max_entries: MAX_ZIP_ENTRIES, max_total_bytes: MAX_ZIP_TOTAL };
    let mut zip = lantern_zip::Archive::open(bytes, limits).map_err(|e| FormatError::Corrupt(format!("invalid .lottie archive: {e}")))?;
    let mut target: Option<String> = None;
    if let Ok(Some(mbytes)) = zip.read("manifest.json", MAX_JSON)
        && let Ok(manifest) = serde_json::from_slice::<Value>(&mbytes)
        && let Some(id) = manifest
            .get("animations")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|a| a.get("id"))
            .and_then(Value::as_str)
            .filter(|id| is_safe_id(id))
    {
        target = Some(format!("animations/{id}.json"));
    }
    let path = target.unwrap_or_else(|| "animations/animation.json".to_string());
    let anim = zip
        .read(&path, MAX_JSON)
        .map_err(|e| FormatError::Corrupt(e.to_string()))?
        .ok_or_else(|| FormatError::Corrupt(format!("missing `{path}` in .lottie archive")))?;
    serde_json::from_slice(&anim).map_err(|e| FormatError::Corrupt(format!("invalid Lottie JSON in `{path}`: {e}")))
}

fn is_safe_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Evaluate a parsed Lottie v5 animation JSON at `frame`, returning a Lantern Fig `Document` with
/// editable vector/shape layers inside a clipping artboard frame.
pub fn evaluate_frame(root: &Value, frame: f64, name: &str) -> Result<(Document, Vec<String>), FormatError> {
    let w = num(root, "w").unwrap_or(512.0).clamp(1.0, MAX_DIM);
    let h = num(root, "h").unwrap_or(512.0).clamp(1.0, MAX_DIM);
    let title = str_of(root, "nm").filter(|s| !s.trim().is_empty()).unwrap_or(name);
    let mut doc = Document::new(clip(title));
    let page = doc.first_page().ok_or_else(|| FormatError::Corrupt("failed to create page".into()))?;
    let comp = doc.alloc_id();
    let mut comp_node = Node::new(comp, NodeKind::Frame, clip(title), w, h);
    comp_node.clip = true;
    comp_node.fills.clear();
    doc.insert(comp_node, page, None).map_err(|e| FormatError::Corrupt(e.to_string()))?;

    let mut assets = BTreeMap::new();
    for a in list(root, "assets") {
        if let Some(id) = str_of(a, "id")
            && a.get("layers").and_then(Value::as_array).is_some()
        {
            assets.insert(id.to_string(), a);
        }
    }
    let mut ev = Evaluator { doc, assets, warnings: Vec::new(), seen: BTreeSet::new(), layers_used: 0 };
    ev.eval_layers(list(root, "layers"), comp, frame, 0);
    Ok((ev.doc, ev.warnings))
}

struct Evaluator<'a> {
    doc: Document,
    assets: BTreeMap<String, &'a Value>,
    warnings: Vec<String>,
    seen: BTreeSet<String>,
    layers_used: usize,
}

impl<'a> Evaluator<'a> {
    fn warn(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if self.seen.len() < MAX_NOTES && self.seen.insert(msg.clone()) {
            self.warnings.push(msg);
        }
    }

    fn eval_layers(&mut self, layers: &'a [Value], parent: NodeId, frame: f64, depth: usize) {
        if depth > MAX_DEPTH {
            self.warn("Lottie precompositions nested too deeply were skipped");
            return;
        }
        let mut by_ind: BTreeMap<i64, &'a Value> = BTreeMap::new();
        for l in layers.iter().take(MAX_LAYERS) {
            if let Some(ind) = l.get("ind").and_then(Value::as_i64) {
                by_ind.insert(ind, l);
            }
        }
        // Lottie lists topmost layer first; Lantern Fig draws children bottom to top.
        for l in layers.iter().take(MAX_LAYERS).rev() {
            if self.layers_used >= MAX_LAYERS {
                self.warn("Lottie layer limit reached; remaining layers were skipped");
                break;
            }
            if l.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let ip = num(l, "ip").unwrap_or(0.0);
            let op = num(l, "op").unwrap_or(f64::INFINITY);
            if frame < ip || frame >= op {
                continue;
            }
            self.layers_used += 1;
            let xf = layer_world_transform(l, &by_ind, frame);
            let opacity = (eval_scalar(l.get("ks").and_then(|k| k.get("o")), frame, 100.0) / 100.0).clamp(0.0, 1.0) as f32;
            let layer_name = str_of(l, "nm").filter(|s| !s.is_empty()).map(clip).unwrap_or_else(|| "Layer".into());
            let masks = list(l, "masksProperties");
            let container = if !masks.is_empty() {
                let gid = self.doc.alloc_id();
                let mut g = Node::new(gid, NodeKind::Group, layer_name.clone(), 0.0, 0.0);
                g.opacity = opacity;
                if self.doc.insert(g, parent, None).is_err() {
                    continue;
                }
                self.add_masks(masks, gid, xf, frame);
                gid
            } else {
                parent
            };
            let target_opacity = if !masks.is_empty() { 1.0 } else { opacity };
            match l.get("ty").and_then(Value::as_i64) {
                Some(4) => self.eval_shape_group(list(l, "shapes"), container, xf, target_opacity, frame, &layer_name, 0),
                Some(1) => self.eval_solid(l, container, xf, target_opacity, &layer_name),
                Some(0) => self.eval_precomp(l, container, xf, target_opacity, frame, &layer_name, depth + 1),
                Some(3) => {} // Null layer: transform parent only.
                Some(_) | None => {}
            }
            if container != parent {
                let _ = self.doc.fit_to_children(container);
            }
        }
    }

    fn eval_solid(&mut self, l: &Value, parent: NodeId, xf: Affine, opacity: f32, name: &str) {
        let w = num(l, "sw").unwrap_or(0.0).clamp(0.0, MAX_DIM);
        let h = num(l, "sh").unwrap_or(0.0).clamp(0.0, MAX_DIM);
        let color = str_of(l, "sc").and_then(Color::from_hex).unwrap_or(Color::BLACK);
        let id = self.doc.alloc_id();
        let mut n = Node::new(id, NodeKind::Rectangle, name, w, h);
        n.transform = xf;
        n.opacity = opacity;
        n.fills = vec![Paint::solid(color)];
        let _ = self.doc.insert(n, parent, None);
    }

    fn eval_precomp(&mut self, l: &Value, parent: NodeId, xf: Affine, opacity: f32, frame: f64, name: &str, depth: usize) {
        let Some(ref_id) = str_of(l, "refId") else { return };
        let Some(&asset) = self.assets.get(ref_id) else { return };
        let w = num(l, "w").unwrap_or(512.0).clamp(1.0, MAX_DIM);
        let h = num(l, "h").unwrap_or(512.0).clamp(1.0, MAX_DIM);
        let st = num(l, "st").unwrap_or(0.0);
        let id = self.doc.alloc_id();
        let mut f = Node::new(id, NodeKind::Frame, name, w, h);
        f.transform = xf;
        f.opacity = opacity;
        f.clip = true;
        f.fills.clear();
        if self.doc.insert(f, parent, None).is_ok() {
            self.eval_layers(list(asset, "layers"), id, frame - st, depth);
        }
    }

    fn add_masks(&mut self, masks: &[Value], group: NodeId, xf: Affine, frame: f64) {
        for m in masks {
            if let Some(mut path) = eval_shape_path(m.get("pt"), frame) {
                path.apply_affine(xf);
                self.insert_path(group, "Mask", path, vec![Paint::solid(Color::BLACK)], Vec::new(), 0.0, 1.0, true);
            }
        }
    }

    fn eval_shape_group(&mut self, items: &[Value], parent: NodeId, xf: Affine, opacity: f32, frame: f64, name: &str, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        let mut group_xf = xf;
        let mut group_op = opacity;
        for it in items {
            if str_of(it, "ty") == Some("tr") {
                group_xf = group_xf * eval_transform(it, frame);
                group_op *= (eval_scalar(it.get("o"), frame, 100.0) / 100.0).clamp(0.0, 1.0) as f32;
            }
        }
        let mut style = ShapeStyle::new(group_op);
        let mut trim: Option<(f64, f64, f64)> = None;
        for it in items {
            if it.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            match str_of(it, "ty") {
                Some("fl") => {
                    let c = eval_color(it.get("c"), frame);
                    let o = (eval_scalar(it.get("o"), frame, 100.0) / 100.0).clamp(0.0, 1.0) as f32;
                    let mut p = Paint::solid(c);
                    p.opacity = o;
                    style.fills.push(p);
                }
                Some("st") => {
                    let c = eval_color(it.get("c"), frame);
                    let o = (eval_scalar(it.get("o"), frame, 100.0) / 100.0).clamp(0.0, 1.0) as f32;
                    let mut p = Paint::solid(c);
                    p.opacity = o;
                    style.strokes.push(p);
                    style.stroke_w = eval_scalar(it.get("w"), frame, 1.0).max(0.0);
                    style.cap = match it.get("lc").and_then(Value::as_i64) {
                        Some(2) => StrokeCap::Round,
                        Some(3) => StrokeCap::Square,
                        _ => StrokeCap::None,
                    };
                    style.join = match it.get("lj").and_then(Value::as_i64) {
                        Some(2) => StrokeJoin::Round,
                        Some(3) => StrokeJoin::Bevel,
                        _ => StrokeJoin::Miter,
                    };
                }
                Some("tm") => {
                    let s = eval_scalar(it.get("s"), frame, 0.0);
                    let e = eval_scalar(it.get("e"), frame, 100.0);
                    let o = eval_scalar(it.get("o"), frame, 0.0);
                    trim = Some((s, e, o));
                }
                _ => {}
            }
        }
        for it in items {
            if it.get("hd").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let item_name = str_of(it, "nm").filter(|s| !s.is_empty()).map(clip).unwrap_or_else(|| name.to_string());
            match str_of(it, "ty") {
                Some("gr") => {
                    self.eval_shape_group(list(it, "it"), parent, group_xf, group_op, frame, &item_name, depth + 1);
                }
                Some("rc") => {
                    let path = apply_trim_opt(rect_path(it, frame), trim);
                    self.insert_styled(parent, &item_name, path, group_xf, &style);
                }
                Some("el") => {
                    let path = apply_trim_opt(ellipse_path(it, frame), trim);
                    self.insert_styled(parent, &item_name, path, group_xf, &style);
                }
                Some("sr") => {
                    let path = apply_trim_opt(polystar_path(it, frame), trim);
                    self.insert_styled(parent, &item_name, path, group_xf, &style);
                }
                Some("sh") => {
                    if let Some(path) = eval_shape_path(it.get("ks"), frame) {
                        let path = apply_trim_opt(path, trim);
                        self.insert_styled(parent, &item_name, path, group_xf, &style);
                    }
                }
                _ => {}
            }
        }
    }

    fn insert_styled(&mut self, parent: NodeId, name: &str, mut path: BezPath, xf: Affine, style: &ShapeStyle) {
        if path.elements().is_empty() {
            return;
        }
        path.apply_affine(xf);
        let id = self.insert_path(parent, name, path, style.fills.clone(), style.strokes.clone(), style.stroke_w, style.opacity, false);
        if let Some(id) = id
            && let Some(n) = self.doc.node_mut(id)
        {
            n.stroke.cap_start = style.cap;
            n.stroke.cap_end = style.cap;
            n.stroke.join = style.join;
        }
    }

    fn insert_path(
        &mut self,
        parent: NodeId,
        name: &str,
        mut path: BezPath,
        fills: Vec<Paint>,
        strokes: Vec<Paint>,
        stroke_w: f64,
        opacity: f32,
        is_mask: bool,
    ) -> Option<NodeId> {
        let b = path.bounding_box();
        if ![b.x0, b.y0, b.x1, b.y1].iter().all(|v| v.is_finite()) {
            return None;
        }
        path.apply_affine(Affine::translate((-b.x0, -b.y0)));
        let id = self.doc.alloc_id();
        let net = VectorNetwork::from_path(&path);
        let mut n = Node::new(id, NodeKind::Vector { network: net.into() }, name, b.width().max(0.0), b.height().max(0.0));
        n.transform = Affine::translate((b.x0, b.y0));
        n.fills = fills;
        n.strokes = strokes;
        if stroke_w > 0.0 {
            n.stroke.weight = stroke_w;
        }
        n.opacity = opacity;
        n.is_mask = is_mask;
        self.doc.insert(n, parent, None).ok()?;
        Some(id)
    }
}

fn layer_world_transform(l: &Value, by_ind: &BTreeMap<i64, &Value>, frame: f64) -> Affine {
    let mut chain = Vec::new();
    let mut visited = BTreeSet::new();
    let mut cur = Some(l);
    for _ in 0..MAX_DEPTH {
        let Some(node) = cur else { break };
        chain.push(node.get("ks").map_or(Affine::IDENTITY, |ks| eval_transform(ks, frame)));
        let Some(parent_ind) = node.get("parent").and_then(Value::as_i64) else { break };
        if !visited.insert(parent_ind) {
            break;
        }
        cur = by_ind.get(&parent_ind).copied();
    }
    chain.into_iter().rev().fold(Affine::IDENTITY, |acc, m| acc * m)
}

fn eval_transform(ks: &Value, frame: f64) -> Affine {
    let a = eval_vec2(ks.get("a"), frame, [0.0, 0.0]);
    let p = eval_vec2(ks.get("p"), frame, [0.0, 0.0]);
    let s = eval_vec2(ks.get("s"), frame, [100.0, 100.0]);
    let r = eval_scalar(ks.get("r"), frame, 0.0).to_radians();
    Affine::translate((p[0], p[1]))
        * Affine::rotate(r)
        * Affine::scale_non_uniform(s[0] / 100.0, s[1] / 100.0)
        * Affine::translate((-a[0], -a[1]))
}

fn eval_scalar(prop: Option<&Value>, frame: f64, default: f64) -> f64 {
    eval_vec(prop, frame).first().copied().filter(|v| v.is_finite()).unwrap_or(default)
}

fn eval_vec2(prop: Option<&Value>, frame: f64, default: [f64; 2]) -> [f64; 2] {
    let v = eval_vec(prop, frame);
    [
        v.first().copied().filter(|x| x.is_finite()).unwrap_or(default[0]),
        v.get(1).copied().filter(|x| x.is_finite()).unwrap_or(default[1]),
    ]
}

fn eval_color(prop: Option<&Value>, frame: f64) -> Color {
    let v = eval_vec(prop, frame);
    let r = v.first().copied().unwrap_or(0.0);
    let g = v.get(1).copied().unwrap_or(0.0);
    let b = v.get(2).copied().unwrap_or(0.0);
    let scale = if r > 1.0 || g > 1.0 || b > 1.0 { 1.0 / 255.0 } else { 1.0 };
    Color::new((r * scale).clamp(0.0, 1.0) as f32, (g * scale).clamp(0.0, 1.0) as f32, (b * scale).clamp(0.0, 1.0) as f32, 1.0)
}

/// Evaluate a Lottie animated (`a == 1`) or static (`a == 0`) numeric/vector property at `frame`.
fn eval_vec(prop: Option<&Value>, frame: f64) -> Vec<f64> {
    let Some(prop) = prop else { return Vec::new() };
    let animated = prop.get("a").and_then(Value::as_i64) == Some(1);
    let Some(k) = prop.get("k") else { return Vec::new() };
    if !animated {
        return json_nums(k);
    }
    let Some(kfs) = k.as_array() else { return json_nums(k) };
    let kfs = &kfs[..kfs.len().min(MAX_KEYFRAMES)];
    if kfs.is_empty() {
        return Vec::new();
    }
    let first_t = num(&kfs[0], "t").unwrap_or(0.0);
    if frame <= first_t || kfs.len() == 1 {
        return kfs[0].get("s").map(json_nums).unwrap_or_default();
    }
    for pair in kfs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let t0 = num(a, "t").unwrap_or(0.0);
        let t1 = num(b, "t").unwrap_or(t0);
        if frame <= t1 {
            let start = a.get("s").map(json_nums).unwrap_or_default();
            if a.get("h").and_then(Value::as_i64) == Some(1) || (t1 - t0).abs() < 1e-9 {
                return start;
            }
            let end = a.get("e").or_else(|| b.get("s")).map(json_nums).unwrap_or_else(|| start.clone());
            let raw_u = ((frame - t0) / (t1 - t0)).clamp(0.0, 1.0);
            let u = eval_cubic_ease(a.get("o"), a.get("i"), raw_u);
            return start
                .iter()
                .enumerate()
                .map(|(idx, &sv)| {
                    let ev = end.get(idx).copied().unwrap_or(sv);
                    sv + (ev - sv) * u
                })
                .collect();
        }
    }
    kfs.last().and_then(|kf| kf.get("s").or_else(|| kf.get("e"))).map(json_nums).unwrap_or_default()
}

fn eval_cubic_ease(o: Option<&Value>, i: Option<&Value>, t: f64) -> f64 {
    let x1 = first_axis(o, "x").unwrap_or(0.0).clamp(0.0, 1.0);
    let y1 = first_axis(o, "y").unwrap_or(0.0);
    let x2 = first_axis(i, "x").unwrap_or(1.0).clamp(0.0, 1.0);
    let y2 = first_axis(i, "y").unwrap_or(1.0);
    if (x1 - y1).abs() < 1e-6 && (x2 - y2).abs() < 1e-6 {
        return t;
    }
    // Solve B_x(u) = t via Newton-Raphson, then return B_y(u).
    let mut u = t;
    for _ in 0..8 {
        let bx = cubic_1d(x1, x2, u) - t;
        let dx = cubic_1d_deriv(x1, x2, u);
        if dx.abs() < 1e-7 {
            break;
        }
        u = (u - bx / dx).clamp(0.0, 1.0);
    }
    cubic_1d(y1, y2, u)
}

fn first_axis(v: Option<&Value>, key: &str) -> Option<f64> {
    let f = v?.get(key)?;
    match f {
        Value::Array(a) => a.first().and_then(Value::as_f64).filter(|x| x.is_finite()),
        _ => f.as_f64().filter(|x| x.is_finite()),
    }
}

fn cubic_1d(p1: f64, p2: f64, u: f64) -> f64 {
    let inv = 1.0 - u;
    3.0 * inv * inv * u * p1 + 3.0 * inv * u * u * p2 + u * u * u
}

fn cubic_1d_deriv(p1: f64, p2: f64, u: f64) -> f64 {
    let inv = 1.0 - u;
    3.0 * inv * inv * p1 + 6.0 * inv * u * (p2 - p1) + 3.0 * u * u * (1.0 - p2)
}

fn eval_shape_path(prop: Option<&Value>, frame: f64) -> Option<BezPath> {
    let prop = prop?;
    let animated = prop.get("a").and_then(Value::as_i64) == Some(1);
    let k = prop.get("k")?;
    let shape_val = if !animated {
        k
    } else {
        let kfs = k.as_array()?;
        let kfs = &kfs[..kfs.len().min(MAX_KEYFRAMES)];
        let picked = kfs.iter().rev().find(|kf| num(kf, "t").unwrap_or(0.0) <= frame).or_else(|| kfs.first())?;
        picked.get("s").and_then(|s| s.as_array().and_then(|a| a.first()).or(Some(s)))?
    };
    bezier_from_lottie(shape_val)
}

fn bezier_from_lottie(v: &Value) -> Option<BezPath> {
    let verts = list(v, "v");
    let ins = list(v, "i");
    let outs = list(v, "o");
    let n = verts.len().min(MAX_VERTICES);
    if n == 0 {
        return None;
    }
    let pt = |arr: &[Value], idx: usize| -> Point {
        let pair = arr.get(idx).and_then(Value::as_array);
        let x = pair.and_then(|a| a.first()).and_then(Value::as_f64).filter(|x| x.is_finite()).unwrap_or(0.0);
        let y = pair.and_then(|a| a.get(1)).and_then(Value::as_f64).filter(|x| x.is_finite()).unwrap_or(0.0);
        Point::new(x, y)
    };
    let closed = v.get("c").and_then(Value::as_bool).unwrap_or(false);
    let mut path = BezPath::new();
    let p0 = pt(verts, 0);
    path.move_to(p0);
    let seg_count = if closed { n } else { n.saturating_sub(1) };
    for idx in 0..seg_count {
        let next = (idx + 1) % n;
        let a = pt(verts, idx);
        let b = pt(verts, next);
        let o = pt(outs, idx);
        let i = pt(ins, next);
        if o.x == 0.0 && o.y == 0.0 && i.x == 0.0 && i.y == 0.0 {
            path.line_to(b);
        } else {
            path.curve_to(Point::new(a.x + o.x, a.y + o.y), Point::new(b.x + i.x, b.y + i.y), b);
        }
    }
    if closed {
        path.close_path();
    }
    Some(path)
}

fn rect_path(it: &Value, frame: f64) -> BezPath {
    let p = eval_vec2(it.get("p"), frame, [0.0, 0.0]);
    let s = eval_vec2(it.get("s"), frame, [0.0, 0.0]);
    let r = eval_scalar(it.get("r"), frame, 0.0).max(0.0).min(s[0].abs().min(s[1].abs()) * 0.5);
    let rect = lantern_fig_doc::geom::Rect::from_center_size(Point::new(p[0], p[1]), (s[0].abs(), s[1].abs()));
    if r > 0.0 { rect.to_rounded_rect(r).to_path(0.1) } else { rect.to_path(0.1) }
}

fn ellipse_path(it: &Value, frame: f64) -> BezPath {
    let p = eval_vec2(it.get("p"), frame, [0.0, 0.0]);
    let s = eval_vec2(it.get("s"), frame, [0.0, 0.0]);
    lantern_fig_doc::geom::kurbo::Ellipse::new(Point::new(p[0], p[1]), (s[0].abs() * 0.5, s[1].abs() * 0.5), 0.0).to_path(0.1)
}

fn polystar_path(it: &Value, frame: f64) -> BezPath {
    let pts = (eval_scalar(it.get("pt"), frame, 5.0).round() as usize).clamp(3, 128);
    let p = eval_vec2(it.get("p"), frame, [0.0, 0.0]);
    let or = eval_scalar(it.get("or"), frame, 50.0).abs();
    let ir = eval_scalar(it.get("ir"), frame, or * 0.5).abs();
    let rot = eval_scalar(it.get("r"), frame, 0.0).to_radians() - std::f64::consts::FRAC_PI_2;
    let is_star = it.get("sy").and_then(Value::as_i64).unwrap_or(1) == 1;
    let mut path = BezPath::new();
    let total = if is_star { pts * 2 } else { pts };
    for idx in 0..total {
        let angle = rot + std::f64::consts::TAU * (idx as f64) / (total as f64);
        let rad = if is_star && idx % 2 == 1 { ir } else { or };
        let pt = Point::new(p[0] + rad * angle.cos(), p[1] + rad * angle.sin());
        if idx == 0 {
            path.move_to(pt);
        } else {
            path.line_to(pt);
        }
    }
    path.close_path();
    path
}

fn apply_trim_opt(path: BezPath, trim: Option<(f64, f64, f64)>) -> BezPath {
    match trim {
        Some((s, e, o)) => trim_path(&path, s, e, o),
        None => path,
    }
}

/// Trim `path` to percentage interval `[start_pct, end_pct]` shifted by `offset_deg`.
pub fn trim_path(path: &BezPath, start_pct: f64, end_pct: f64, offset_deg: f64) -> BezPath {
    let lo = (start_pct.min(end_pct) / 100.0).clamp(0.0, 1.0);
    let hi = (start_pct.max(end_pct) / 100.0).clamp(0.0, 1.0);
    if (lo <= 1e-6 && hi >= 1.0 - 1e-6 && offset_deg.abs() < 1e-6) || path.elements().is_empty() {
        return path.clone();
    }
    if (hi - lo).abs() < 1e-6 {
        return BezPath::new();
    }
    let mut segs: Vec<(CubicBez, f64)> = Vec::new();
    let mut cur = Point::ORIGIN;
    let mut start = Point::ORIGIN;
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                cur = p;
                start = p;
            }
            PathEl::LineTo(p) => {
                let c = line_to_cubic(cur, p);
                segs.push((c, Line::new(cur, p).arclen(1e-4)));
                cur = p;
            }
            PathEl::CurveTo(c1, c2, p) => {
                let c = CubicBez::new(cur, c1, c2, p);
                segs.push((c, c.arclen(1e-4)));
                cur = p;
            }
            PathEl::QuadTo(q, p) => {
                let c = lantern_fig_doc::geom::kurbo::QuadBez::new(cur, q, p).raise();
                segs.push((c, c.arclen(1e-4)));
                cur = p;
            }
            PathEl::ClosePath => {
                if cur != start {
                    let c = line_to_cubic(cur, start);
                    segs.push((c, Line::new(cur, start).arclen(1e-4)));
                    cur = start;
                }
            }
        }
    }
    let total: f64 = segs.iter().map(|(_, l)| *l).sum();
    if total <= 1e-9 {
        return BezPath::new();
    }
    let shift = (offset_deg / 360.0).rem_euclid(1.0);
    let a = (lo + shift).rem_euclid(1.0) * total;
    let b = (hi + shift).rem_euclid(1.0) * total;
    let ranges: Vec<(f64, f64)> = if a < b { vec![(a, b)] } else { vec![(a, total), (0.0, b)] };
    let mut out = BezPath::new();
    for (r0, r1) in ranges {
        let mut acc = 0.0;
        let mut started = false;
        for &(seg, len) in &segs {
            let next = acc + len;
            if next > r0 && acc < r1 && len > 1e-9 {
                let t0 = ((r0 - acc) / len).clamp(0.0, 1.0);
                let t1 = ((r1 - acc) / len).clamp(0.0, 1.0);
                let sub = seg.subsegment(t0..t1);
                if !started {
                    out.move_to(sub.p0);
                    started = true;
                }
                out.curve_to(sub.p1, sub.p2, sub.p3);
            }
            acc = next;
        }
    }
    out
}

struct ShapeStyle {
    fills: Vec<Paint>,
    strokes: Vec<Paint>,
    stroke_w: f64,
    cap: StrokeCap,
    join: StrokeJoin,
    opacity: f32,
}

impl ShapeStyle {
    fn new(opacity: f32) -> Self {
        Self { fills: Vec::new(), strokes: Vec::new(), stroke_w: 0.0, cap: StrokeCap::None, join: StrokeJoin::Miter, opacity }
    }
}

fn line_to_cubic(a: Point, b: Point) -> CubicBez {
    let p1 = Point::new(a.x + (b.x - a.x) / 3.0, a.y + (b.y - a.y) / 3.0);
    let p2 = Point::new(a.x + 2.0 * (b.x - a.x) / 3.0, a.y + 2.0 * (b.y - a.y) / 3.0);
    CubicBez::new(a, p1, p2, b)
}

fn json_nums(v: &Value) -> Vec<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()).into_iter().collect(),
        Value::Array(a) => a.iter().filter_map(Value::as_f64).filter(|x| x.is_finite()).collect(),
        _ => Vec::new(),
    }
}

fn list<'v>(v: &'v Value, key: &str) -> &'v [Value] {
    v.get(key).and_then(Value::as_array).map_or(&[][..], Vec::as_slice)
}

fn str_of<'v>(v: &'v Value, key: &str) -> Option<&'v str> {
    v.get(key).and_then(Value::as_str)
}

fn num(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|x| x.is_finite())
}

fn clip(s: &str) -> String {
    s.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use serde_json::json;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn sample_lottie() -> Value {
        json!({
            "v": "5.7.4",
            "fr": 30,
            "ip": 0,
            "op": 60,
            "w": 200,
            "h": 200,
            "nm": "Loader",
            "layers": [{
                "ty": 4,
                "ind": 1,
                "nm": "Badge",
                "ip": 0,
                "op": 60,
                "ks": {
                    "o": {"a": 1, "k": [
                        {"t": 0, "s": [0], "o": {"x": [0.5], "y": [0.5]}, "i": {"x": [0.5], "y": [0.5]}},
                        {"t": 30, "s": [100]}
                    ]},
                    "r": {"a": 0, "k": 0},
                    "p": {"a": 1, "k": [
                        {"t": 0, "s": [20, 20]},
                        {"t": 30, "s": [120, 80]}
                    ]},
                    "a": {"a": 0, "k": [0, 0]},
                    "s": {"a": 0, "k": [100, 100]}
                },
                "shapes": [{
                    "ty": "gr",
                    "nm": "Card",
                    "it": [
                        {"ty": "rc", "nm": "Box", "p": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [60, 40]}, "r": {"a": 0, "k": 6}},
                        {"ty": "fl", "c": {"a": 0, "k": [0.2, 0.4, 0.8, 1]}, "o": {"a": 0, "k": 100}},
                        {"ty": "st", "c": {"a": 0, "k": [0, 0, 0, 1]}, "o": {"a": 0, "k": 100}, "w": {"a": 0, "k": 2}},
                        {"ty": "tr", "p": {"a": 0, "k": [0, 0]}, "a": {"a": 0, "k": [0, 0]}, "s": {"a": 0, "k": [100, 100]}, "r": {"a": 0, "k": 0}, "o": {"a": 0, "k": 100}}
                    ]
                }]
            }]
        })
    }

    #[test]
    fn shape_layer_and_keyframe_interpolation_evaluate_cleanly() {
        let v = sample_lottie();
        let (doc0, w0) = evaluate_frame(&v, 0.0, "Loader").unwrap();
        assert!(w0.is_empty(), "{w0:?}");
        let box0 = doc0.nodes().find(|n| n.name == "Box").unwrap();
        assert!(matches!(box0.kind, NodeKind::Vector { .. }));
        assert_eq!(box0.fills.len(), 1);
        assert_eq!(box0.strokes.len(), 1);
        assert!(box0.opacity < 0.01);

        let (doc15, _) = evaluate_frame(&v, 15.0, "Loader").unwrap();
        let box15 = doc15.nodes().find(|n| n.name == "Box").unwrap();
        assert!((box15.opacity - 0.5).abs() < 0.05, "opacity at midpoint: {}", box15.opacity);
        let p0 = box0.transform.translation();
        let p15 = box15.transform.translation();
        assert!((p15.x - p0.x - 50.0).abs() < 1.0 && (p15.y - p0.y - 30.0).abs() < 1.0, "{p0:?} -> {p15:?}");
    }

    #[test]
    fn trim_path_cuts_bezier_segment() {
        let mut p = BezPath::new();
        p.move_to(Point::new(0.0, 0.0));
        p.line_to(Point::new(100.0, 0.0));
        let trimmed = trim_path(&p, 25.0, 75.0, 0.0);
        let b = trimmed.bounding_box();
        assert!((b.x0 - 25.0).abs() < 0.5 && (b.x1 - 75.0).abs() < 0.5, "{b:?}");
    }

    #[test]
    fn dotlottie_zip_and_precomp_import() {
        let anim = json!({
            "v": "5.7.0", "fr": 30, "ip": 0, "op": 30, "w": 100, "h": 100,
            "assets": [{"id": "comp_1", "layers": [
                {"ty": 1, "ind": 1, "nm": "Bg", "ip": 0, "op": 30, "sw": 80, "sh": 80, "sc": "#336699", "ks": {}}
            ]}],
            "layers": [
                {"ty": 0, "ind": 1, "nm": "Pre", "refId": "comp_1", "w": 100, "h": 100, "ip": 0, "op": 30, "st": 0, "ks": {}}
            ]
        });
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.start_file("manifest.json", SimpleFileOptions::default()).unwrap();
        z.write_all(json!({"animations": [{"id": "main"}]}).to_string().as_bytes()).unwrap();
        z.start_file("animations/main.json", SimpleFileOptions::default()).unwrap();
        z.write_all(anim.to_string().as_bytes()).unwrap();
        let bytes = z.finish().unwrap().into_inner();
        let (doc, warnings) = import(&bytes, "ZipAnim").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(doc.nodes().any(|n| n.name == "Bg"));
    }

    #[test]
    fn cyclic_parents_and_hostile_values_never_panic() {
        let bad = json!({
            "v": "5.0", "fr": 30, "ip": 0, "op": 10, "w": -5, "h": 1e9,
            "layers": [
                {"ty": 4, "ind": 1, "parent": 2, "ip": 0, "op": 10, "ks": {"p": {"a": 1, "k": []}}, "shapes": []},
                {"ty": 4, "ind": 2, "parent": 1, "ip": 0, "op": 10, "ks": {}, "shapes": [{"ty": "sh", "ks": {"a": 0, "k": {"v": [], "i": [], "o": []}}}]}
            ]
        });
        assert!(evaluate_frame(&bad, 0.0, "Hostile").is_ok());
        assert!(try_import(b"{\"document\": {\"type\": \"DOCUMENT\"}}", "rest").is_none());
    }
}
