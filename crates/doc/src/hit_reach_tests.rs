//! Skipping layers by where they may be hit never changes what a hit test finds: on a page of
//! nested, turned, scaled, clipped, masked, hidden and stroked layers, every point gives the same
//! layers with and without it.

use super::*;
use crate::{BoolOp, NodeKind, Segment, Shared, TextData, VectorNetwork, Vertex};
use lantern_fig_color::{Color, Paint};

/// Repeatable numbers in `0..n`.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % n
    }

    fn within(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.below(10_000) as f64 / 10_000.0
    }
}

fn fill(doc: &mut Document, parent: NodeId, depth: usize, r: &mut Numbers) {
    for i in 0..5 {
        let kind = match r.below(9) {
            0 | 1 => NodeKind::Frame,
            2 | 3 => NodeKind::Group,
            4 => NodeKind::Line,
            5 => NodeKind::Ellipse { start: 0.0, sweep: std::f64::consts::TAU, inner: 0.0 },
            6 => NodeKind::Text(Shared::new(TextData::default())),
            // A point far outside the layer's box.
            7 => NodeKind::Vector {
                network: Shared::new(VectorNetwork {
                    vertices: vec![Vertex::new(0.0, 0.0), Vertex::new(90.0, 10.0), Vertex::new(-30.0, 70.0)],
                    segments: vec![Segment::line(0, 1), Segment::line(1, 2)],
                    regions: Vec::new(),
                }),
            },
            _ => NodeKind::Rectangle,
        };
        let holds = matches!(kind, NodeKind::Frame | NodeKind::Group);
        let kind = if holds && r.below(6) == 0 { NodeKind::BooleanOp { op: BoolOp::Union } } else { kind };
        let boolean = matches!(kind, NodeKind::BooleanOp { .. });
        let (x, y, w, h) = (r.within(-60.0, 200.0), r.within(-60.0, 200.0), r.within(1.0, 120.0), r.within(1.0, 120.0));
        let Ok(id) = doc.create(parent, kind, &format!("{depth}.{i}"), x, y, w, h) else { continue };
        let (turn, scale) = (r.below(4), r.within(0.3, 2.5));
        let n = doc.node_mut(id).unwrap();
        if turn == 0 {
            n.transform = n.transform * Affine::rotate(r.within(0.0, 6.0)) * Affine::scale(scale);
        }
        n.visible = r.below(12) != 0;
        n.locked = r.below(12) == 0;
        n.is_mask = r.below(12) == 0;
        n.clip = r.below(2) == 0;
        n.fills = if r.below(3) == 0 { Vec::new() } else { vec![Paint::solid(Color::BLACK)] };
        if r.below(3) == 0 {
            n.strokes = vec![Paint::solid(Color::BLACK)];
            n.stroke.weight = r.within(0.0, 30.0);
        }
        if holds && depth < 4 {
            if boolean {
                doc.create(id, NodeKind::Rectangle, "Operand", 5.0, 5.0, 30.0, 30.0).unwrap();
            } else {
                fill(doc, id, depth + 1, r);
            }
        }
    }
}

#[test]
fn skipping_by_reach_finds_the_same_layers() {
    let mut skipped = 0;
    for seed in 1..=6 {
        let mut doc = Document::new("hits");
        let page = doc.first_page().unwrap();
        fill(&mut doc, page, 0, &mut Numbers(seed));
        assert!(doc.page_reach(page).is_none(), "a page asked about once is scanned as it is");
        let reach = doc.page_reach(page).expect("measured from the second time on");
        // Boolean results lie wherever the caller says: here well outside the operands.
        let far = |_: NodeId, _: &Node| Some(Rect::new(-150.0, -150.0, -120.0, -120.0).to_path(0.1));
        let mut r = Numbers(seed + 100);
        for _ in 0..1500 {
            let (pt, tol) = (Point::new(r.within(-350.0, 450.0), r.within(-350.0, 450.0)), r.within(0.0, 6.0));
            let result: BoolResult = if r.below(2) == 0 { Some(&far) } else { None };
            let also = [None, Some(OutlineHits { hidden: true, bounds: true }), Some(OutlineHits::default())][r.below(3) as usize];
            let opts = HitOpts { locked: r.below(2) == 0, deep: r.below(2) == 0 };
            let scan = |reach| Scan { doc: &doc, pt, tol, result, also, opts, image: None, reach };
            let (all, some) = (scan(None), scan(Some(reach.clone())));
            for top in &doc.node(page).unwrap().children {
                skipped += usize::from(some.misses(*top));
                assert_eq!(some.hit(*top, Affine::IDENTITY, 0), all.hit(*top, Affine::IDENTITY, 0), "seed {seed}, {pt:?}, {tol}");
                let (mut a, mut b) = (Vec::new(), Vec::new());
                some.list(*top, Affine::IDENTITY, 0, &mut a);
                all.list(*top, Affine::IDENTITY, 0, &mut b);
                assert_eq!(a, b, "seed {seed}, {pt:?}, {tol}");
            }
        }
    }
    assert!(skipped > 1000, "layers away from the point are ruled out: {skipped}");
}

#[test]
fn a_change_measures_the_page_again() {
    let mut doc = Document::new("moved");
    let page = doc.first_page().unwrap();
    let id = doc.create(page, NodeKind::Rectangle, "R", 0.0, 0.0, 10.0, 10.0).unwrap();
    let at = |doc: &Document, x: f64| doc.hit_test(page, Point::new(x, 5.0), 0.0, None);
    for _ in 0..3 {
        assert_eq!((at(&doc, 5.0), at(&doc, 505.0)), (Some(id), None));
    }
    doc.node_mut(id).unwrap().transform = Affine::translate((500.0, 0.0));
    for _ in 0..3 {
        assert_eq!((at(&doc, 5.0), at(&doc, 505.0)), (None, Some(id)));
    }
}
