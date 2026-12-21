//! Degenerate input is refused or dropped before the sweep: a panic in it can't be caught on wasm32.

use lantern_fig_geom::kurbo::{BezPath, Point};

use crate::{BoolOp, PathOpsError, boolean, checked};

fn square(x: f64) -> BezPath {
    let mut p = BezPath::new();
    p.move_to((x, 0.0));
    p.line_to((x + 10.0, 0.0));
    p.line_to((x + 10.0, 10.0));
    p.line_to((x, 10.0));
    p.close_path();
    p
}

#[test]
fn a_curve_that_is_almost_a_point_is_an_error_not_a_sweep() {
    let mut tiny = square(0.0);
    tiny.move_to((50.0, 50.0));
    tiny.curve_to((50.0 + 1e-9, 50.0), (50.0, 50.0 + 1e-9), (50.0 + 1e-9, 50.0 + 1e-9));
    tiny.close_path();
    assert_eq!(checked(&tiny), Err(PathOpsError::BadInput));
    assert_eq!(boolean(&[tiny, square(5.0)], BoolOp::Union), Err(PathOpsError::BadInput));
}

#[test]
fn segments_that_stay_on_one_point_are_dropped() {
    let mut p = BezPath::new();
    p.move_to((0.0, 0.0));
    p.line_to((0.0, 0.0));
    p.curve_to((0.0, 0.0), (0.0, 0.0), (0.0, 0.0));
    p.line_to((10.0, 0.0));
    p.line_to((10.0, 10.0));
    p.close_path();
    let clean = checked(&p).unwrap();
    assert_eq!(clean.elements().len(), 4, "the move, two lines and the close are left");
    let union = boolean(&[p, square(20.0)], BoolOp::Union).unwrap();
    assert!(union.elements().len() > 4);
    let _ = Point::ZERO;
}
