//! Smart Animate interpolation and rasterization, with texture uploads on the UI thread.

use std::sync::{Arc, OnceLock};

use lantern_fig_doc::{Document, NodeId};
use lantern_fig_geom::Rect;

use super::actions::texture_scale_for;
use super::detail::Worker;
use super::transition::{SmartPlan, SmartPlanCache};

pub(super) type SmartWorker = Worker<Ask, Option<Rendered>>;

pub(super) struct Ask {
    from: Document,
    from_root: NodeId,
    to: Document,
    to_root: NodeId,
    plan: Arc<OnceLock<SmartPlan>>,
    progress: f64,
    px: f64,
    side: f64,
}

pub(super) struct Rendered {
    image: egui::ColorImage,
    bounds: Rect,
    ms: f64,
}

fn render(ask: &Ask) -> Option<Rendered> {
    #[cfg(not(target_arch = "wasm32"))]
    let start = std::time::Instant::now();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let plan = ask.plan.get_or_init(|| SmartPlan::new(&ask.from, ask.from_root, &ask.to, ask.to_root));
        let doc = plan.interpolate(&ask.from, ask.from_root, &ask.to, ask.to_root, ask.progress);
        let bounds = lantern_fig_render::export_bounds(&doc, ask.to_root)?;
        let pix = lantern_fig_render::render_node(&doc, ask.to_root, texture_scale_for(bounds, ask.px, ask.side))?;
        let image = crate::render_worker::screen_image(&pix, doc.color_profile);
        #[cfg(not(target_arch = "wasm32"))]
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        #[cfg(target_arch = "wasm32")]
        let ms = 0.0;
        Some(Rendered { image, bounds, ms })
    }))
    .ok()
    .flatten()
}

pub(super) struct Shown {
    pub tex: egui::TextureHandle,
    pub bounds: Rect,
    pub ms: f64,
}

/// Requests and visible output for one transition. The worker itself is shared across transitions.
#[derive(Default)]
pub(super) struct Frames {
    plan: SmartPlanCache,
    key: Option<(u64, NodeId, u64, u64)>,
    first_seq: u64,
    last_progress: Option<u64>,
    shown: Option<Shown>,
}

impl Frames {
    pub fn frame(
        &mut self,
        worker: &mut Option<SmartWorker>,
        ctx: &egui::Context,
        from: (&Document, NodeId),
        to: (&Document, NodeId),
        revision: u64,
        px: f64,
        progress: f64,
    ) -> Option<&Shown> {
        let side = ctx.input(|i| i.max_texture_side) as f64 - 2.0;
        let key = (revision, to.1, px.to_bits(), side.to_bits());
        let worker = worker.get_or_insert_with(|| Worker::with_render(ctx, "lantern-fig-present-smart", render));
        let changed = self.key != Some(key);
        if changed {
            worker.discard();
            self.key = Some(key);
            self.shown = None;
        }
        if changed || self.last_progress != Some(progress.to_bits()) {
            self.last_progress = Some(progress.to_bits());
            let seq = worker.submit(Ask {
                from: from.0.clone(),
                from_root: from.1,
                to: to.0.clone(),
                to_root: to.1,
                plan: self.plan.for_frame(revision, to.1),
                progress,
                px,
                side,
            });
            if changed {
                self.first_seq = seq;
            }
        }
        // A completed frame of this transition can be shown while a newer time renders.
        // Waiting exclusively for the latest request would starve playback on slow renders.
        if let Some(answer) = worker.poll()
            && answer.seq >= self.first_seq
            && let Some(Rendered { image, bounds, ms }) = answer.value
        {
            match &mut self.shown {
                Some(shown) => {
                    shown.tex.set(image, egui::TextureOptions::LINEAR);
                    shown.bounds = bounds;
                    shown.ms = ms;
                }
                None => {
                    let tex = ctx.load_texture("present-anim", image, egui::TextureOptions::LINEAR);
                    self.shown = Some(Shown { tex, bounds, ms });
                }
            }
        }
        self.shown.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::{Ask, SmartWorker, render};
    use lantern_fig_doc::{Document, NodeKind};
    use std::sync::Arc;

    #[test]
    fn worker_frame_matches_inline_render() {
        let mut doc = Document::new("Prototype");
        let page = doc.first_page().unwrap();
        let from = doc.create(page, NodeKind::Frame, "From", 0.0, 0.0, 80.0, 80.0).unwrap();
        let to = doc.create(page, NodeKind::Frame, "To", 100.0, 0.0, 80.0, 80.0).unwrap();
        doc.create(from, NodeKind::Rectangle, "Box", 0.0, 0.0, 10.0, 10.0).unwrap();
        doc.create(to, NodeKind::Rectangle, "Box", 40.0, 0.0, 20.0, 20.0).unwrap();
        let ctx = egui::Context::default();
        let mut worker = SmartWorker::with_render(&ctx, "present-smart-test", render);
        let seq = worker.submit(Ask {
            from: doc.clone(),
            from_root: from,
            to: doc.clone(),
            to_root: to,
            plan: Arc::default(),
            progress: 0.5,
            px: 1.0,
            side: 1024.0,
        });
        let answer = worker.wait().unwrap();
        assert_eq!(answer.seq, seq);
        let result = answer.value.unwrap();
        let expected = super::super::smart_interpolate(&doc, from, &doc, to, 0.5);
        assert_eq!(Some(result.bounds), lantern_fig_render::export_bounds(&expected, to));
        let pix = lantern_fig_render::render_node(&expected, to, 1.0).unwrap();
        assert_eq!(result.image.pixels, crate::render_worker::screen_image(&pix, expected.color_profile).pixels);
    }
}
