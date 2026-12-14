use std::rc::Rc;

use super::*;
use crate::el::portal::scan_portal_flags;
use crate::memo::retained::RetainedRegion;
use crate::text::Span;
#[cfg(feature = "media")]
use crate::{NativeSurface, SurfaceFit};
use crate::{Cx, El, Pixels, TextEdit, TextStyle, col, el, text, text_input};

fn oracle_has_path_bind(e: &El) -> bool {
    e.cold.get().is_some_and(|c| {
        c.on_path.is_some()
            || c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|entry| oracle_has_path_bind(&entry.content)))
    })
        || e.memo_children().is_some_and(|m| m.has_path_bind)
        || e.children.iter().any(oracle_has_path_bind)
}

fn oracle_has_surface(e: &El) -> bool {
    e.vis.cold.get().is_some_and(|v| v.has_surface())
        || e.cold.get().is_some_and(|c| {
            c.portal.as_deref().is_some_and(|p| p.portals.iter().any(|entry| oracle_has_surface(&entry.content)))
        })
        || e.memo_children().is_some_and(|m| m.has_surface)
        || e.children.iter().any(oracle_has_surface)
}

fn assert_built_matches_oracle(root: El, scale: f32, label: &str) {
    let mut reference = root.clone();
    reference.key.take_rc();
    reference.flags.set(ElFlags::MEMO_EXTENDED, false);
    let is_wrapped = reference.children.is_empty() && reference.cold.has_memo();

    let (built, _) = Built::new(root, scale, false, None);

    if !is_wrapped {
        reference.expand_memo();
        let ref_children = std::mem::take(&mut reference.children);
        let exp_focused = ref_children.iter().any(has_focused_input);
        let exp_dups = crate::input::key_diagnostics::memo_children_have_duplicates(&reference, &ref_children);
        let exp_virtual = ref_children.iter().any(|c| c.flags.has(ElFlags::HAS_VIRTUAL));
        let (mut exp_portal, mut exp_target) = (false, false);
        for c in &ref_children {
            let (p, t) = scan_portal_flags(c);
            exp_portal |= p;
            exp_target |= t;
        }
        let exp_shared_reusable = !exp_dups && ref_children.iter().all(el_flatten_reusable);
        let exp_shared_path_bind = ref_children.iter().any(oracle_has_path_bind);
        let exp_shared_pixels = ref_children.iter().any(el_has_pixels);
        let exp_shared_surface = ref_children.iter().any(oracle_has_surface);
        let exp_shared_retained = ref_children.iter().any(el_has_retained);

        assert_eq!(built.children.focused_input, exp_focused, "{label}: Shared::focused_input");
        assert_eq!(built.children.duplicate_keys, exp_dups, "{label}: Shared::duplicate_keys");
        assert_eq!(built.children.has_virtual, exp_virtual, "{label}: Shared::has_virtual");
        assert_eq!(built.children.has_portal, exp_portal, "{label}: Shared::has_portal");
        assert_eq!(built.children.has_overlay_target, exp_target, "{label}: Shared::has_overlay_target");
        assert_eq!(built.children.reusable, exp_shared_reusable, "{label}: Shared::reusable");
        assert_eq!(built.children.has_path_bind, exp_shared_path_bind, "{label}: Shared::has_path_bind");
        assert_eq!(built.children.has_pixels, exp_shared_pixels, "{label}: Shared::has_pixels");
        assert_eq!(built.children.has_surface, exp_shared_surface, "{label}: Shared::has_surface");
        assert_eq!(built.children.has_retained, exp_shared_retained, "{label}: Shared::has_retained");
    } else {
        reference.cold.take_memo();
    }

    let exp_reusable = built.children.reusable && !built.children.duplicate_keys && el_flatten_reusable(&reference);
    let exp_path_bind = built.children.has_path_bind || oracle_has_path_bind(&reference);
    let exp_pixels = built.children.has_pixels || el_has_pixels(&reference);
    let exp_surface = built.children.has_surface || oracle_has_surface(&reference);
    let exp_retained = built.children.has_retained || el_has_retained(&reference);
    let (root_portal, root_target) = reference
        .cold
        .get()
        .and_then(|c| c.portal.as_deref())
        .map_or((false, false), |p| (!p.portals.is_empty(), p.overlay_target.is_some()));

    assert_eq!(built.reusable, exp_reusable, "{label}: Built::reusable");
    assert_eq!(built.has_path_bind, exp_path_bind, "{label}: Built::has_path_bind");
    assert_eq!(built.has_pixels, exp_pixels, "{label}: Built::has_pixels");
    assert_eq!(built.has_surface, exp_surface, "{label}: Built::has_surface");
    assert_eq!(built.has_retained, exp_retained, "{label}: Built::has_retained");
    assert_eq!(built.has_portal, built.children.has_portal || root_portal, "{label}: Built::has_portal");
    assert_eq!(
        built.has_overlay_target,
        built.children.has_overlay_target || root_target,
        "{label}: Built::has_overlay_target",
    );
}

#[test]
fn single_pass_seal_matches_every_flag_across_nested_portals_and_wrappers() {
    let mut focused = TextEdit::new("focused");
    focused.focused = true;
    let px = Pixels::from_rgba(1, 1, vec![255, 0, 0, 255]);
    let region = RetainedRegion::new();

    // Plain reusable tree.
    let plain = col().key("root").children([
        text("hello").key("a"),
        col().key("b").children([text("world").key("c")]),
    ]);
    assert_built_matches_oracle(plain, 2.0, "plain");

    // Duplicate sibling keys under a child.
    let dups = col().child(col().key("dup-parent").children([el().key("x"), el().key("x")]));
    assert_built_matches_oracle(dups, 1.0, "duplicate-keys");

    // Focused input, path bind, pixels, overlay_target, and retained region.
    let rich = col().children([
        text_input(&focused, TextStyle::new(14.0, 400.0)).key("inp"),
        el().key("bound").bind_path(|_, _| {}),
        el().key("img").pixels(&px),
        el().key("host").overlay_target("layer"),
        region.view("ret", |_: &(), _: &mut Cx<()>| el()).size(40.0, 20.0),
    ]);
    assert_built_matches_oracle(rich, 1.5, "rich-flags");

    // Portal content boundary: focused_input / path_bind / pixels propagate out of portal content,
    // while duplicate keys and overlay_target inside portal content do NOT.
    let portal_content = col().children([
        el().key("dup"),
        el().key("dup"),
        el().key("nested-target").overlay_target("inner-layer"),
        el().key("portal-px").pixels(&px),
        el().key("portal-bind").bind_path(|_, _| {}),
        text_input(&focused, TextStyle::new(14.0, 400.0)).key("portal-focus"),
    ]);
    let with_portal = col().child(el().key("trigger").portal("layer", portal_content));
    let (portal_built, _) = Built::new(with_portal.clone(), 2.0, false, None);
    assert_built_matches_oracle(with_portal, 2.0, "portal-boundaries");
    assert!(portal_built.has_portal);
    assert!(!portal_built.has_overlay_target, "overlay_target inside portal entry must not leak");
    assert!(!portal_built.children.duplicate_keys, "duplicate keys inside portal entry must not leak");
    assert!(portal_built.children.focused_input);
    assert!(portal_built.has_pixels);
    assert!(portal_built.has_path_bind);
    assert!(!portal_built.reusable);

    // Direct wrapper around an inner Built placeholder preserves shared Rc<Shared> and flags
    // without cloning or double-counting shared root allocations.
    let (inner, inner_key) = Built::new(
        col()
            .key("inner")
            .portal("layer", el().pixels(&px).bind_path(|_, _| {}))
            .child(text("inside")),
        2.0,
        false,
        None,
    );
    let placeholder = inner.placeholder(inner_key);
    assert_built_matches_oracle(placeholder.clone(), 2.0, "direct-wrapper");
    let (wrapped, _) = Built::new(placeholder, 2.0, false, None);
    assert!(Rc::ptr_eq(&wrapped.children, &inner.children));
    assert!(crate::el::ElColdSlot::cold_ptr_eq(&wrapped.root.cold, &inner.root.cold));
    assert_eq!(wrapped.has_portal, inner.has_portal);
    assert_eq!(wrapped.has_pixels, inner.has_pixels);
    assert_eq!(wrapped.has_path_bind, inner.has_path_bind);
    assert!(wrapped.max_subtree_bytes >= inner.own_bytes);
}

#[test]
fn single_pass_seal_shrinks_doubling_slack_and_prekeys_text_shapes() {
    let mut padded_content = String::with_capacity(256);
    padded_content.push_str("hi");
    let mut t_el = text(padded_content).key("lbl");
    {
        let spec = t_el.text.as_mut().expect("text spec");
        let mut padded_spans = Vec::with_capacity(16);
        padded_spans.push(Span { start: 0, end: 2, ..Span::default() });
        spec.spans = padded_spans.into();
        // Short TextStr strings inline with zero heap capacity; SharedSpans freeze exact-fit slices.
        assert!(spec.content.is_inline());
        assert_eq!(spec.content.capacity(), 0);
        assert_eq!(spec.spans.capacity(), spec.spans.len());
    }

    let mut nested = col().key("nested");
    nested.children.reserve(32);
    nested.children.push(t_el);
    assert!(nested.children.capacity() >= 32);

    let mut root = col().key("root");
    root.children.reserve(64);
    root.children.push(nested);
    assert!(root.children.capacity() >= 64);

    let (built, key) = Built::new(root, 2.0, false, None);
    assert_eq!(key.as_deref(), Some("root"));
    assert_eq!(built.root.children.capacity(), 0);
    assert_eq!(built.children.children.len(), 1);

    let sealed_nested = &built.children.children[0];
    assert_eq!(sealed_nested.children.len(), 1);
    assert_eq!(
        sealed_nested.children.capacity(),
        sealed_nested.children.len(),
        "nested Vec<El> slack must shrink to exact fit",
    );

    let sealed_text = sealed_nested.children[0].text.as_deref().expect("sealed text");
    assert_eq!(sealed_text.content.capacity(), 0, "short TextSpec::content stays inline with zero slack");
    assert_eq!(sealed_text.spans.capacity(), sealed_text.spans.len(), "TextSpec::spans slack must shrink");
    assert_eq!(
        sealed_text.shape().map(|s| s.0),
        Some(2.0f32.to_bits()),
        "plain text must be prekeyed at seal scale",
    );

    // Expanding a memo placeholder materializes `Box<[El]>` back into `Vec<El>` cleanly.
    let mut expanded = built.placeholder(key).child(el().key("extra"));
    expanded.expand_memo();
    assert_eq!(expanded.children.len(), 2);
    assert_eq!(expanded.children[0].key.as_deref(), Some("nested"));
    assert_eq!(expanded.children[1].key.as_deref(), Some("extra"));
}
#[cfg(feature = "media")]
#[test]
fn single_pass_seal_handles_nested_memo_extended_duplicate_keys_and_surfaces() {
    let surf = NativeSurface::new();

    // Nested memo carrying a NativeSurface inside a parent memo propagates `has_surface` and
    // `max_subtree_bytes` without double-counting the nested child's `own_bytes`.
    let (child_built, child_key) = Built::new(
        col()
            .key("child-memo")
            .child(el().key("video").size(32.0, 32.0).native_surface(&surf, SurfaceFit::Fill))
            .child(text("x".repeat(4096)).key("payload")),
        2.0,
        false,
        None,
    );
    assert!(child_built.has_surface);
    assert!(child_built.children.has_surface);

    let parent_el = col()
        .key("parent")
        .child(child_built.placeholder(child_key))
        .child(text("sibling").key("sib"));
    assert_built_matches_oracle(parent_el.clone(), 2.0, "nested-memo-with-surface");
    let (parent_built, _) = Built::new(parent_el, 2.0, false, None);
    assert!(parent_built.has_surface);
    assert!(parent_built.children.has_surface);
    assert!(parent_built.reusable);
    assert!(parent_built.max_subtree_bytes >= child_built.own_bytes);
    assert!(
        parent_built.own_bytes < child_built.own_bytes,
        "parent memo must not double-count nested memo subtree bytes ({} vs {})",
        parent_built.own_bytes,
        child_built.own_bytes,
    );

    // Surface inside a portal entry also sets `has_surface`.
    let portal_surf = col().child(
        el().key("trigger")
            .portal("layer", el().size(16.0, 16.0).native_surface(&surf, SurfaceFit::Fit)),
    );
    assert_built_matches_oracle(portal_surf.clone(), 1.0, "portal-surface");
    let (portal_surf_built, _) = Built::new(portal_surf, 1.0, false, None);
    assert!(portal_surf_built.has_surface);
    assert!(portal_surf_built.has_portal);

    // Extended memo placeholder whose own child collides with a key inside `Shared::children`
    // must flag `duplicate_keys` and disable flatten reuse.
    let (ext_inner, ext_key) = Built::new(
        col().key("ext-host").child(el().key("dup")),
        1.0,
        false,
        None,
    );
    assert!(!ext_inner.children.duplicate_keys);
    let extended_with_dup = col().child(ext_inner.placeholder(ext_key).child(el().key("dup")));
    assert_built_matches_oracle(extended_with_dup.clone(), 1.0, "extended-placeholder-dup");
    let (ext_built, _) = Built::new(extended_with_dup, 1.0, false, None);
    assert!(ext_built.children.duplicate_keys);
    assert!(!ext_built.children.reusable);
    assert!(!ext_built.reusable);
}
