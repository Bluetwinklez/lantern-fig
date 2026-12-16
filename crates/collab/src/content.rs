// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Server-side authorization for content-only collaboration links.

use std::collections::BTreeSet;

use lantern_fig_doc::color::{Paint, PaintKind};
use lantern_fig_doc::{Document, ImageData, NodeKind, TextData};

use crate::{Change, Entry, Json, Prop};

pub const CONTENT_ONLY: &str = "Content Editor links can change text and replace existing image fills";

/// Authorize the entire batch against the current document. Asset additions may only supply new
/// content-addressed images actually used by a replacement in this batch. Strict replica apply
/// still checks the asset bytes, hash and other document invariants.
pub(crate) fn allows(doc: &Document, changes: &[Change]) -> bool {
    let mut seen = BTreeSet::new();
    let mut assets = BTreeSet::new();
    let mut images = BTreeSet::new();
    for change in changes {
        match change {
            Change::Set { id, prop, value } if seen.insert((*id, *prop)) => {
                let Some(node) = doc.node(*id).filter(|n| !n.locked && n.source.is_none()) else { return false };
                let allowed = match prop {
                    Prop::Kind => text_change(&node.kind, value),
                    Prop::Fills => image_change(&node.fills, value, &mut images),
                    _ => false,
                };
                if !allowed {
                    return false;
                }
            }
            Change::Put { entry: Entry::Image(key), .. }
                if ImageData::claims_content_hash(key) && !doc.images.contains_key(key) && assets.insert(key.as_str()) => {}
            _ => return false,
        }
    }
    assets.iter().all(|key| images.contains(*key)) && images.iter().all(|key| doc.images.contains_key(key) || assets.contains(key.as_str()))
}

fn text_change(old: &NodeKind, value: &Json) -> bool {
    let (NodeKind::Text(old), Ok(NodeKind::Text(new))) = (old, value.read::<NodeKind>("kind")) else { return false };
    if old.characters == new.characters {
        return old == &new;
    }
    let mut expected: TextData = (**old).clone();
    let a = &old.characters;
    let b = &new.characters;
    let prefix = a.chars().zip(b.chars()).take_while(|(a, b)| a == b).map(|(c, _)| c.len_utf8()).sum::<usize>();
    let (a_tail, b_tail) = (&a[prefix..], &b[prefix..]);
    let suffix = a_tail.chars().rev().zip(b_tail.chars().rev()).take_while(|(a, b)| a == b).map(|(c, _)| c.len_utf8()).sum::<usize>();
    let start = a[..prefix].chars().count();
    let end = start + a_tail[..a_tail.len() - suffix].chars().count();
    expected.replace_range(start, end, &b_tail[..b_tail.len() - suffix]);
    // An edit may invalidate imported measurements, but may never write new ones.
    if new.saved_breaks.is_none() {
        expected.saved_breaks = None;
    }
    if new.saved_size.is_none() {
        expected.saved_size = None;
    }
    &expected == &*new
}

fn image_change(old: &[Paint], value: &Json, images: &mut BTreeSet<String>) -> bool {
    let Ok(new) = value.read::<Vec<Paint>>("fills") else { return false };
    old.len() == new.len()
        && old.iter().zip(new).all(|(before, after)| {
            let mut expected = before.clone();
            if let (PaintKind::Image(previous), PaintKind::Image(next)) = (&mut expected.kind, &after.kind)
                && previous.image != next.image
            {
                previous.image.clone_from(&next.image);
                images.insert(next.image.clone());
            }
            // Paint's equality deliberately ignores the typed colour's alpha.
            expected == after && expected.color_alpha == after.color_alpha
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use lantern_fig_doc::color::{ImageScaleMode, Paint};
    use lantern_fig_doc::{Document, ImageData, Node, NodeKind, TextData};

    use super::allows;
    use crate::message::{self, Access, ClientMsg, ServerMsg};
    use crate::{CONTENT_ONLY, Change, Client, Entry, Json, Limits, Outgoing, Prop, Server};

    #[test]
    fn content_link_allows_characters_and_rejects_a_mixed_batch() {
        let mut doc = Document::new("Content");
        let page = doc.first_page().unwrap();
        let id = doc.alloc_id();
        let kind = NodeKind::Text(TextData { characters: "Before".into(), ..TextData::default() }.into());
        doc.insert(Node::new(id, kind, "Copy", 100.0, 24.0), page, None).unwrap();
        let mut server = Server::new(doc, "", Limits::default());
        let ClientMsg::Hello(mut hello) = Client::hello("file", "", "Editor", "#FF8800") else { panic!("no hello") };
        let (client, _) = server.join_as(hello.clone(), Access::Content).unwrap();
        let mut kind = server.document().node(id).unwrap().kind.clone();
        let NodeKind::Text(text) = &mut kind else { panic!("no text layer") };
        text.characters = "After ☀".into();
        let change = Change::Set { id, prop: Prop::Kind, value: Json::of(&kind).unwrap() };
        let message = |batch_id, changes| ClientMsg::Changes { base_seq: 0, batch_id, changes };
        let mixed = vec![change.clone(), Change::Set { id, prop: Prop::Width, value: Json::of(&120.0).unwrap() }];
        let out = server.receive(client, message(1, mixed));
        assert!(matches!(out.as_slice(), [Outgoing::To(_, ServerMsg::Reject { reason, .. })] if reason == CONTENT_ONLY));
        assert_ne!(server.document().node(id).unwrap().kind, kind);
        server.receive(client, message(2, vec![change]));
        assert_eq!(server.document().node(id).unwrap().kind, kind);
        let NodeKind::Text(text) = &mut kind else { panic!("no text layer") };
        text.characters.push('!');
        text.paragraph_spacing = 12.0;
        let proposed = Change::Set { id, prop: Prop::Kind, value: Json::of(&kind).unwrap() };
        assert!(!allows(server.document(), &[proposed]));
        hello.client_version = "0.15.0 comments".into();
        let (_, out) = server.join_as(hello, Access::Content).unwrap();
        assert!(matches!(out.first(), Some(Outgoing::To(_, ServerMsg::Welcome { access: Access::View, .. }))));
        assert_eq!(Access::Content.for_version(&message::client_version()), Access::Content);
    }

    #[test]
    fn image_replacement_requires_an_existing_fill_and_only_the_needed_asset() {
        let mut doc = Document::new("Pictures");
        let page = doc.first_page().unwrap();
        let id = doc.alloc_id();
        let mut node = Node::new(id, NodeKind::Rectangle, "Picture", 24.0, 24.0);
        node.fills = vec![Paint::image("old", ImageScaleMode::Fit)];
        doc.images.insert("old".into(), ImageData::new(Arc::new(vec![1]), 1, 1));
        doc.insert(node, page, None).unwrap();
        let hash = "a".repeat(64);
        let mut new = Paint::image(hash.as_str(), ImageScaleMode::Fit);
        let asset = Change::Put { entry: Entry::Image(hash), value: Json(serde_json::Value::Null) };
        let fills = |new| Change::Set { id, prop: Prop::Fills, value: Json::of(&vec![new]).unwrap() };
        assert!(allows(&doc, &[asset.clone(), fills(new.clone())]));
        assert!(!allows(&doc, &[asset.clone()]));
        assert!(!allows(&doc, &[fills(new.clone())]));
        new.opacity = 0.5;
        assert!(!allows(&doc, &[asset, fills(new)]));
        assert!(!allows(&doc, &[Change::Delete { id }]));
    }
}
