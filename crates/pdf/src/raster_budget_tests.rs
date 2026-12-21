//! One raster budget per export: many large rasters together come out smaller instead of
//! adding up to gigabytes.

use lantern_fig_doc::Document;

use crate::PdfOptions;
use crate::draw::{Exporter, MAX_RASTER_SIDE, RASTER_BUDGET_PIXELS};

#[test]
fn a_thousand_full_size_rasters_stay_within_the_export_budget() {
    let doc = Document::new("budget");
    let opts = PdfOptions::default();
    let exporter = Exporter::new(&doc, &opts);
    let side = MAX_RASTER_SIDE;
    let mut total = 0u64;
    for _ in 0..1000 {
        let k = exporter.charge_raster(side, side, 1.0);
        assert!(k > 0.0 && k <= 1.0);
        total += ((side * k).ceil() * (side * k).ceil()) as u64;
    }
    // Past the budget each raster is a small one (4096 pixels at least), never zero.
    assert!(total < RASTER_BUDGET_PIXELS + 1000 * 5000, "{total} pixels asked for in all");
}

#[test]
fn rasters_under_the_budget_are_not_degraded() {
    let doc = Document::new("budget");
    let opts = PdfOptions::default();
    let exporter = Exporter::new(&doc, &opts);
    assert_eq!(exporter.charge_raster(100.0, 100.0, 2.0), 2.0);
}
