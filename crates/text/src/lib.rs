// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Lantern Fig text: fonts, shaping and layout.
//!
//! Fonts come from the optional lantern-fonts build input (Inter and friends, embedded at build time)
//! and, on desktop, from the system's font folders. [`layout`] turns a text node's
//! [`TextData`](lantern_fig_doc::TextData) into positioned glyphs, lines and decorations; the renderer
//! fills [`Glyph::path`]s and the editor uses [`TextLayout::caret`] / [`TextLayout::hit`].
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod breaks;
pub mod color;
pub mod display;
#[cfg(target_arch = "wasm32")]
mod embedded;
pub mod fontdb;
mod layout;
mod onpath;

pub use breaks::{backspace_step, grapheme_step, keep_all_matches_css};
pub use color::{ColorBitmap, ColorInk, ColorLayer};
pub use fontdb::{
    Axis, LANTERN_FONTS, Coords, EMOJI_FAMILIES, Face, FaceIdentity, FontDb, LocalFont, NamedInstance, Rescan, add_local_fonts, axis_label, db,
    face_identity, face_with_char, family_names, family_style_weights, family_styles, find_face, has_family, installed_fonts_known, load_font_bytes,
    load_local_font, local_only, no_coords, opt_out_of_system_fonts, rescan_system_fonts, scan_system_fonts, scan_system_fonts_on_demand,
    system_fonts_scanned, take_wanted_local_fonts,
};
pub use layout::{Decoration, Glyph, Line, TextLayout, layout};
pub use onpath::OnPath;

use lantern_fig_doc::{Node, NodeKind, TextAlignV, TextAutoResize};

/// One cached layout: the exact text and box it was made for.
struct Cached {
    text: lantern_fig_doc::TextData,
    w: Option<u64>,
    h: Option<u64>,
    layout: std::sync::Arc<TextLayout>,
    /// What it costs the cache ([`weight`]).
    weight: usize,
    /// When it was last asked for ([`LayoutCache::tick`]).
    used: u64,
}

/// A rough size of an entry: the text cloned into it and the glyphs laid out from it.
fn weight(t: &lantern_fig_doc::TextData) -> usize {
    512 + t.characters.len().saturating_mul(64) + t.runs.len().saturating_mul(96)
}

impl Cached {
    fn is_for(&self, t: &lantern_fig_doc::TextData, w: Option<u64>, h: Option<u64>) -> bool {
        self.w == w && self.h == h && self.text == *t
    }
}

/// Cached layouts by a cheap fingerprint; entries are confirmed with `TextData`'s full equality.
#[derive(Default)]
struct LayoutCache {
    buckets: std::collections::HashMap<u64, Vec<Cached>>,
    len: usize,
    /// The sum of the entries' [`Cached::weight`].
    bytes: usize,
    /// Counts lookups, to tell which entry was used last.
    tick: u64,
}

impl LayoutCache {
    /// Drop the quarter of the entries that were used longest ago, so a full cache loses its
    /// coldest texts one batch at a time instead of starting over.
    fn evict_coldest(&mut self) {
        let mut used: Vec<u64> = self.buckets.values().flatten().map(|e| e.used).collect();
        if used.is_empty() {
            return;
        }
        used.sort_unstable();
        let cut = used[used.len() / 4];
        let (mut len, mut bytes) = (0, 0);
        self.buckets.retain(|_, bucket| {
            bucket.retain(|e| e.used > cut);
            len += bucket.len();
            bytes += bucket.iter().map(|e| e.weight).sum::<usize>();
            !bucket.is_empty()
        });
        (self.len, self.bytes) = (len, bytes);
    }

    fn full(&self) -> bool {
        self.len >= LAYOUT_CACHE_MAX || self.bytes >= LAYOUT_CACHE_BYTES
    }
}

/// Layouts kept before the coldest start to go (a page of distinct texts stays cached while it
/// renders, pans and zooms).
#[cfg(not(test))]
const LAYOUT_CACHE_MAX: usize = 16_384;
#[cfg(test)]
const LAYOUT_CACHE_MAX: usize = 64;
/// The most the cached texts and their layouts are estimated to weigh ([`weight`]).
const LAYOUT_CACHE_BYTES: usize = 96 * 1024 * 1024;
/// Entries per fingerprint (texts that compare unequal to themselves, e.g. NaN sizes, can't pile up).
const BUCKET_MAX: usize = 8;

fn layout_cache() -> &'static std::sync::Mutex<LayoutCache> {
    static C: std::sync::OnceLock<std::sync::Mutex<LayoutCache>> = std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

static LAYOUT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Forget cached layouts (after fonts were added). Bumps [`layout_generation`].
pub fn clear_layout_cache() {
    let mut c = layout_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *c = LayoutCache::default();
    // Bumped under the lock, so a layout begun with the old fonts can't be stored after the clear.
    LAYOUT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Changes whenever text may lay out differently than before (fonts were added), so renders kept
/// from before are stale.
pub fn layout_generation() -> u64 {
    LAYOUT_GENERATION.load(std::sync::atomic::Ordering::Relaxed)
}

/// The parts of a text that usually tell texts apart, hashed cheaply (no formatting).
fn fingerprint(t: &lantern_fig_doc::TextData, w: Option<u64>, h: Option<u64>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hs = std::collections::hash_map::DefaultHasher::new();
    t.characters.hash(&mut hs);
    t.style.font_family.hash(&mut hs);
    t.style.font_style.hash(&mut hs);
    t.style.font_size.to_bits().hash(&mut hs);
    t.runs.len().hash(&mut hs);
    (w, h).hash(&mut hs);
    hs.finish()
}

/// Layout with a process-wide cache keyed by the text content/style and box size.
pub fn layout_cached(t: &lantern_fig_doc::TextData, w: Option<f64>, h: Option<f64>) -> std::sync::Arc<TextLayout> {
    let (wb, hb) = (w.map(f64::to_bits), h.map(f64::to_bits));
    let key = fingerprint(t, wb, hb);
    let started = {
        let mut c = layout_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        c.tick += 1;
        let tick = c.tick;
        if let Some(l) = c.buckets.get_mut(&key).and_then(|b| b.iter_mut().find(|c| c.is_for(t, wb, hb))) {
            l.used = tick;
            return l.layout.clone();
        }
        layout_generation()
    };
    store_layout(key, t, (wb, hb), std::sync::Arc::new(layout(t, w, h)), started)
}

/// Cache a layout begun in generation `started`, unless the fonts changed since (it may use the
/// old ones); returns it either way.
fn store_layout(
    key: u64,
    t: &lantern_fig_doc::TextData,
    (wb, hb): (Option<u64>, Option<u64>),
    l: std::sync::Arc<TextLayout>,
    started: u64,
) -> std::sync::Arc<TextLayout> {
    let mut c = layout_cache().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if layout_generation() != started {
        return l;
    }
    if c.full() {
        c.evict_coldest();
    }
    c.tick += 1;
    let tick = c.tick;
    let added = weight(t);
    let bucket = c.buckets.entry(key).or_default();
    if bucket.iter().any(|c| c.is_for(t, wb, hb)) {
        // Another thread laid it out meanwhile.
        return l;
    }
    let dropped = if bucket.len() >= BUCKET_MAX { Some(bucket.remove(0).weight) } else { None };
    bucket.push(Cached { text: t.clone(), w: wb, h: hb, layout: l.clone(), weight: added, used: tick });
    c.len = c.len + 1 - usize::from(dropped.is_some());
    c.bytes = (c.bytes + added).saturating_sub(dropped.unwrap_or(0));
    l
}

/// Lay out a text node at its current box, returning the (shared, cached) layout and the vertical
/// offset that applies its vertical alignment.
pub fn layout_node(n: &Node) -> Option<(std::sync::Arc<TextLayout>, f64)> {
    let NodeKind::Text(t) = &n.kind else { return None };
    // Text on a path has no box: one line per paragraph, placed by its path.
    if t.path.is_some() {
        return Some((layout_cached(t, None, None), 0.0));
    }
    let l = layout_cached(t, Some(n.width), Some(n.height));
    let dy = match (t.auto_resize, t.align_v) {
        (TextAutoResize::WidthAndHeight | TextAutoResize::Height, _) => 0.0,
        (_, TextAlignV::Top) => 0.0,
        (_, TextAlignV::Middle) => (n.height - l.height) / 2.0,
        (_, TextAlignV::Bottom) => n.height - l.height,
    };
    Some((l, dy))
}

/// The box size a text node should have after its content or style changed, per its resize mode:
/// the size its file saved while the text is as saved ([`TextData::saved_size_for`]).
pub fn auto_size(n: &Node) -> Option<(f64, f64)> {
    let NodeKind::Text(t) = &n.kind else { return None };
    if t.path.is_some() {
        return None;
    }
    if let Some(saved) = t.saved_size_for(n.width) {
        return Some(saved);
    }
    match t.auto_resize {
        TextAutoResize::WidthAndHeight => {
            let l = layout_cached(t, None, None);
            Some((l.width.ceil().max(1.0), l.height.max(1.0)))
        }
        TextAutoResize::Height => {
            let l = layout_cached(t, Some(n.width), None);
            Some((n.width, l.height.max(1.0)))
        }
        TextAutoResize::None | TextAutoResize::Truncate => None,
    }
}

#[cfg(test)]
mod behaviour_tests;
#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod cjk_fallback_tests;
#[cfg(test)]
mod layout_dedupe_tests;
#[cfg(test)]
mod line_separator_tests;
#[cfg(test)]
mod list_tests;
#[cfg(test)]
mod metrics_tests;
#[cfg(test)]
mod onpath_tests;
#[cfg(test)]
mod rtl_list_tests;
#[cfg(test)]
mod saved_breaks_tests;
#[cfg(test)]
mod tail_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod vietnamese_tests;
