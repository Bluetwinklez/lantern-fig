//! The layers on the canvas for screen readers: children of the canvas's node, one for each layer in
//! view, holding the layers inside it as the layer tree does. Each says its name, its type, where it
//! is on screen and whether it is selected; activating one selects it.

use egui::accesskit::{Action, Rect as Bounds, Role};
use egui::{Context, Id};
use lantern_fig_doc::{Node, NodeId, NodeKind};
use serde_json::json;

use crate::i18n::tr;
use crate::{FigApp, a11y};

/// Most layers described, and most looked at to find them (each frame while a screen reader runs).
const MOST: usize = 400;
const MOST_LOOKED_AT: usize = 5_000;
/// Characters read of a text layer.
const MOST_CHARS: usize = 300;

/// The node of layer `layer` under the canvas `canvas`.
pub(crate) fn id_of(canvas: Id, layer: NodeId) -> Id {
    canvas.with(("layer_node", layer.0))
}

/// Describe the layers in view under the canvas's node (`canvas`, already written this frame).
pub(super) fn show(app: &mut FigApp, ctx: &Context, canvas: Id) {
    if !a11y::active(ctx) {
        return;
    }
    let Ok(ds) = app.session.ds() else { return };
    let (doc, view) = (ds.doc.clone(), app.canvas.rect);
    let mut described = 0;
    let mut chosen = None;
    // Front to back, as the layers panel lists them; a layer's own come right after it.
    let mut left: Vec<(NodeId, Id)> = doc.node(ds.page).map(|p| p.children.iter().map(|c| (*c, canvas)).collect()).unwrap_or_default();
    for _ in 0..MOST_LOOKED_AT {
        let Some((layer, parent)) = left.pop() else { break };
        let Some(n) = doc.node(layer).filter(|n| n.visible) else { continue };
        let Some(b) = doc.world_bounds(layer) else { continue };
        let on_screen = egui::Rect::from_two_pos(app.to_screen(b.x0, b.y0), app.to_screen(b.x1, b.y1));
        if !on_screen.is_finite() || !on_screen.intersects(view) {
            continue;
        }
        let id = id_of(canvas, layer);
        ctx.register_accesskit_parent(id, parent);
        write(ctx, id, n, on_screen, ds.selection.contains(&layer));
        if ctx.input(|i| i.has_accesskit_action_request(id, Action::Click)) {
            chosen = Some(layer);
        }
        described += 1;
        if described == MOST {
            break;
        }
        // A boolean group and a section hiding its contents are one layer on the canvas.
        if !matches!(n.kind, NodeKind::BooleanOp { .. } | NodeKind::Section { contents_hidden: true }) {
            left.extend(n.children.iter().map(|c| (*c, id)));
        }
    }
    if let Some(layer) = chosen {
        app.run("select.set", json!({"ids": [layer]}));
    }
}

fn write(ctx: &Context, id: Id, n: &Node, rect: egui::Rect, selected: bool) {
    let kind = tr(n.kind.label());
    let says = if n.locked { format!("{kind}, {}", tr("locked")) } else { kind.to_string() };
    ctx.accesskit_node_builder(id, |node| {
        node.set_role(Role::GraphicsObject);
        node.set_label(if n.name.is_empty() { kind } else { n.name.as_str() });
        node.set_description(says);
        if let NodeKind::Text(text) = &n.kind {
            node.set_value(text.characters.chars().take(MOST_CHARS).collect::<String>());
        }
        node.set_bounds(Bounds { x0: rect.min.x.into(), y0: rect.min.y.into(), x1: rect.max.x.into(), y1: rect.max.y.into() });
        node.set_selected(selected);
        node.add_action(Action::Click);
    });
}
