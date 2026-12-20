use std::rc::Rc;

use super::super::{
    Built, BuiltRc, SiblingRange, el_has_pixels, el_has_retained, has_focused_input,
    has_input_or_ime,
};
use super::{CLOSURE_BOX_BYTES, SealFlags, scan_portal_content_flags};
use crate::el::portal::PortalEntry;
use crate::el::{
    El, ElPortalCold, EscapeBand, NodePortalCold, OverlayTarget, col, el, row, text_input,
};
use crate::{Cx, Pixels, RetainedRegion, TextEdit, TextStyle};

const POPOVERS: OverlayTarget = OverlayTarget::new("seal-portal-test");

fn portal_of(node: &El) -> &ElPortalCold {
    node.cold.get().unwrap().portal.as_deref().unwrap()
}

fn build_memo_dag(leaf: El) -> BuiltRc {
    let (mut m, _) = Built::new(col().child(leaf), 1.0, false, None);
    for _ in 0..32 {
        let body = row()
            .child(m.placeholder(Some(Rc::from("a"))))
            .child(m.placeholder(Some(Rc::from("b"))));
        m = Built::new(body, 1.0, false, None).0;
    }
    m
}

fn build_portal_memo_dag(leaf: El) -> BuiltRc {
    let (mut m, _) = Built::new(el().portal(POPOVERS, leaf), 1.0, false, None);
    for _ in 0..32 {
        let body = row()
            .child(m.placeholder(Some(Rc::from("a"))))
            .child(m.placeholder(Some(Rc::from("b"))));
        m = Built::new(el().portal(POPOVERS, body), 1.0, false, None).0;
    }
    m
}

#[test]
fn shared_has_input_or_ime_skips_depth_32_memo_dag_and_keeps_size_pinned() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<super::super::Shared>(), 32);
    assert_eq!(
        std::mem::size_of::<ElPortalCold>(),
        std::mem::size_of::<NodePortalCold>() + std::mem::size_of::<Vec<PortalEntry>>(),
    );

    let region = RetainedRegion::new();
    let plan_with_sibling = |sib: El| {
        Built::new(
            col()
                .child(region.view("ret", |_: &(), _: &mut Cx<()>| el()).size(40.0, 20.0))
                .child(sib),
            1.0,
            false,
            None,
        )
        .0
    };

    let empty_dag = build_memo_dag(el());
    assert!(!empty_dag.children.has_input_or_ime);
    assert!(!empty_dag.children.focused_input);
    assert!(!has_input_or_ime(&empty_dag.placeholder(None)));
    let planned_empty = plan_with_sibling(empty_dag.placeholder(Some(Rc::from("dag"))));
    let plan = planned_empty.retained_siblings.as_deref().expect("plain memo sibling eligible");
    assert_eq!(plan.ranges(), &[SiblingRange { start: 1, end: 2 }]);

    let ime_dag = build_memo_dag(el().ime_cursor());
    assert!(ime_dag.children.has_input_or_ime);
    assert!(!ime_dag.children.focused_input);
    assert!(has_input_or_ime(&ime_dag.placeholder(None)));
    assert!(plan_with_sibling(ime_dag.placeholder(Some(Rc::from("dag")))).retained_siblings.is_none());

    let (wrapped_ime, _) = Built::new(ime_dag.placeholder(None).offset(1.0, 0.0), 1.0, false, None);
    assert!(wrapped_ime.children.has_input_or_ime);
    assert!(has_input_or_ime(&wrapped_ime.placeholder(None)));

    let unfocused = TextEdit::new("draft");
    let unfocused_dag = build_memo_dag(text_input(&unfocused, TextStyle::new(14.0, 400.0)));
    assert!(unfocused_dag.children.has_input_or_ime);
    assert!(!unfocused_dag.children.focused_input);
    assert!(has_input_or_ime(&unfocused_dag.placeholder(None)));
    assert!(
        plan_with_sibling(unfocused_dag.placeholder(Some(Rc::from("dag"))))
            .retained_siblings
            .is_none()
    );

    let mut focused = TextEdit::new("active");
    focused.focused = true;
    let focused_dag = build_memo_dag(text_input(&focused, TextStyle::new(14.0, 400.0)));
    assert!(focused_dag.children.has_input_or_ime);
    assert!(focused_dag.children.focused_input);
    assert!(has_input_or_ime(&focused_dag.placeholder(None)));

    // An `IME_CURSOR` directly on a nested memo root propagates into the enclosing `Shared`.
    let (root_ime, _) = Built::new(el().ime_cursor(), 1.0, false, None);
    assert!(!root_ime.children.has_input_or_ime);
    assert!(has_input_or_ime(&root_ime.placeholder(None)));
    let (outer, _) = Built::new(col().child(root_ime.placeholder(None)), 1.0, false, None);
    assert!(outer.children.has_input_or_ime);
}

#[test]
fn portal_sealed_flags_isolate_subtrees_serve_predicates_and_invalidate_on_mutation() {
    let px = Pixels::from_rgba(1, 1, vec![255, 0, 0, 255]);
    let region = RetainedRegion::new();
    let mut focused = TextEdit::new("focused");
    focused.focused = true;

    // Unsealed portals keep `sealed_flags == 0` and fall back to scanning `portals`.
    let unsealed = el().portal(POPOVERS, el().ime_cursor());
    assert_eq!(portal_of(&unsealed).sealed_flags, 0);
    assert_eq!(portal_of(&unsealed).cached_portal_flags(), None);
    assert!(has_input_or_ime(&unsealed));
    assert!(el_has_pixels(&el().portal(POPOVERS, el().pixels(&px))));

    // Outer and inner portal caches record only their own `portals`'s `PORTAL_PROPAGATE` bits:
    // host flags, sibling flags, child flags, and non-propagating bits never leak into them.
    let (nested, _) = Built::new(
        el().bind_path(|_, _| {})
            .portal(
                POPOVERS,
                el().overlay_target(POPOVERS)
                    .portal(
                        POPOVERS,
                        col().child(el().key("dup")).child(el().key("dup")),
                    )
                    .child(el().ime_cursor()),
            )
            .child(el().pixels(&px)),
        1.0,
        false,
        None,
    );
    let outer_portal = portal_of(&nested.root);
    assert_eq!(
        outer_portal.sealed_flags,
        ElPortalCold::SEALED_VALID | SealFlags::HAS_INPUT_OR_IME.bits(),
    );
    let inner_portal = portal_of(&outer_portal.portals[0].content);
    assert_eq!(inner_portal.sealed_flags, ElPortalCold::SEALED_VALID);
    assert!(nested.has_path_bind);
    assert!(nested.has_pixels);
    assert!(!nested.has_overlay_target);

    // Sibling portals and multi-entry portals stay isolated and accumulate across entries.
    let (siblings, _) = Built::new(
        row()
            .child(el().portal(POPOVERS, el()))
            .child(
                el().portal(POPOVERS, el().bind_path(|_, _| {}))
                    .portal(POPOVERS, el().ime_cursor()),
            ),
        1.0,
        false,
        None,
    );
    assert_eq!(portal_of(&siblings.children.children[0]).sealed_flags, ElPortalCold::SEALED_VALID);
    assert_eq!(
        portal_of(&siblings.children.children[1]).sealed_flags,
        ElPortalCold::SEALED_VALID
            | SealFlags::HAS_PATH_BIND.bits()
            | SealFlags::HAS_INPUT_OR_IME.bits(),
    );

    // Depth-32 shared portal DAGs answer all four predicates and shared-portal scans in O(1)
    // with `visited == None`.
    let cases = [
        (el(), false, false, false, false),
        (el().pixels(&px), true, false, false, false),
        (region.view("r", |_: &(), _: &mut Cx<()>| el()), false, true, false, false),
        (el().ime_cursor(), false, false, false, true),
        (text_input(&focused, TextStyle::new(14.0, 400.0)), false, false, true, true),
    ];
    for (leaf, exp_px, exp_ret, exp_focus, exp_ime) in cases {
        let dag = build_portal_memo_dag(leaf);
        assert_ne!(portal_of(&dag.root).sealed_flags & ElPortalCold::SEALED_VALID, 0);
        assert_eq!(el_has_pixels(&dag.root), exp_px);
        assert_eq!(el_has_retained(&dag.root), exp_ret);
        assert_eq!(has_focused_input(&dag.root), exp_focus);
        assert_eq!(has_input_or_ime(&dag.root), exp_ime);

        let mut flags = SealFlags::EMPTY;
        let mut visited = None;
        scan_portal_content_flags(&dag.root, &mut flags, &mut visited);
        assert!(visited.is_none());
        assert_eq!(flags.has(SealFlags::HAS_PIXELS), exp_px);
        assert_eq!(flags.has(SealFlags::HAS_RETAINED), exp_ret);
        assert_eq!(flags.has(SealFlags::FOCUSED_INPUT), exp_focus);
        assert_eq!(flags.has(SealFlags::HAS_INPUT_OR_IME), exp_ime);

        let (wrapped, _) = Built::new(dag.placeholder(None).offset(1.0, 0.0), 1.0, false, None);
        assert_eq!(wrapped.has_pixels, exp_px);
        assert_eq!(wrapped.has_retained, exp_ret);
        assert_eq!(has_input_or_ime(&wrapped.root), exp_ime);
    }

    // Mutating a sealed portal clone clears `sealed_flags` on the clone without perturbing the
    // cached original.
    let (base, _) = Built::new(el().portal(POPOVERS, el()), 1.0, false, None);
    assert_eq!(portal_of(&base.root).sealed_flags, ElPortalCold::SEALED_VALID);

    let with_ime = base.root.clone().portal(POPOVERS, el().ime_cursor());
    assert_eq!(portal_of(&with_ime).sealed_flags, 0);
    assert_eq!(portal_of(&base.root).sealed_flags, ElPortalCold::SEALED_VALID);
    assert!(has_input_or_ime(&with_ime));
    assert!(!has_input_or_ime(&base.root));
    let (resealed, _) = Built::new(with_ime, 1.0, false, None);
    assert_eq!(
        portal_of(&resealed.root).sealed_flags,
        ElPortalCold::SEALED_VALID | SealFlags::HAS_INPUT_OR_IME.bits(),
    );

    assert_eq!(portal_of(&base.root.clone().overlay_target(POPOVERS)).sealed_flags, 0);
    assert_eq!(portal_of(&base.root.clone().overlay_target("")).sealed_flags, 0);
    assert!(el().overlay_target("").cold.get().is_none());
    assert_eq!(portal_of(&base.root.clone().escape_band(EscapeBand::MODAL)).sealed_flags, 0);

    let mut via_mut = base.root.clone();
    let _ = via_mut.cold_mut().portal_mut();
    assert_eq!(portal_of(&via_mut).sealed_flags, 0);

    // Draining `portals` directly (as commit relocation does) cannot surface stale bits.
    let mut drained = resealed.root.clone();
    {
        let p = drained.cold.rare_get_mut_if_some().unwrap().portal.as_deref_mut().unwrap();
        let taken = std::mem::take(&mut p.portals);
        assert_eq!(taken.len(), 2);
        assert_ne!(p.sealed_flags & ElPortalCold::SEALED_VALID, 0);
        assert_eq!(p.cached_portal_flags(), Some(0));
    }
    assert!(!has_input_or_ime(&drained));
}

#[test]
fn portal_finish_preserves_portals_before_handlers_before_children_order() {
    let payload = [7u8; 256];
    let shared_press = el().on_press(move |_: &mut ()| {
        std::hint::black_box(payload);
    });
    let rc_hdr = 2 * std::mem::size_of::<usize>();
    let portal_first = (rc_hdr + 256) - CLOSURE_BOX_BYTES;

    let host = shared_press
        .clone()
        .on_secondary_press(|_: &mut (), _, _| {})
        .portal(POPOVERS, shared_press.ime_cursor())
        .child(el().bind_path(|_, _| {}));
    let (built, _) = Built::new(host, 1.0, false, None);
    assert_eq!(built.closure_extra_bytes, portal_first);
    assert!(built.has_path_bind);
    assert_eq!(
        portal_of(&built.root).sealed_flags,
        ElPortalCold::SEALED_VALID | SealFlags::HAS_INPUT_OR_IME.bits(),
    );
}
