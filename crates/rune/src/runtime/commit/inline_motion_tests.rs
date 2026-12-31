use super::*;
use super::flatten_tests::{assert_nodes_match, run_flatten};
use crate::{Color, Env, col, el};

#[test]
fn inline_instant_motion_skips_node_cold_and_unblocks_plain_reuse() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 104);

    let custom = Anim::new(rune_motion::Curve::linear(0.25));
    let neg_zero = Anim { delay: -0.0, ..Anim::INSTANT };
    let tree = col()
        .key("root")
        .size(200.0, 120.0)
        .child(el().key("unset").size(20.0, 20.0))
        .child(el().key("frame").size(20.0, 20.0).frame_motion(Anim::INSTANT))
        .child(el().key("frame-spring").size(20.0, 20.0).frame_motion(Spring::NONE))
        .child(el().key("opac").size(20.0, 20.0).opacity_motion(Anim::INSTANT))
        .child(el().key("opac-spring").size(20.0, 20.0).opacity_motion(Spring::NONE))
        .child(el().key("both").size(20.0, 20.0).frame_motion(Anim::INSTANT).opacity_motion(Anim::INSTANT))
        .child(el().key("combo").size(20.0, 20.0).transition(crate::Transition::none()).frame_motion(Anim::INSTANT).opacity_motion(Spring::NONE))
        .child(el().key("labeled").size(20.0, 20.0).label("L").frame_motion(Anim::INSTANT))
        .child(el().key("traced").size(20.0, 20.0).frame_motion(Anim::INSTANT).opacity_motion(Anim::INSTANT).trace_name("row"))
        .child(el().key("neg-zero").size(20.0, 20.0).frame_motion(neg_zero))
        .child(el().key("to-custom").size(20.0, 20.0).frame_motion(Anim::INSTANT).frame_motion(custom))
        .child(el().key("to-instant").size(20.0, 20.0).frame_motion(custom).frame_motion(Anim::INSTANT))
        .child(el().key("custom").size(20.0, 20.0).frame_motion(custom).opacity_motion(custom));

    assert!(rune_core::render_used::layer_isolation_used());

    let cloned = tree.clone();
    let (borrowed, tb, taffy_b) = run_flatten(&tree, None);
    let (owned_shared, ts, taffy_s) = run_flatten(cloned, None);
    let (owned, to, taffy_o) = run_flatten(tree, None);
    assert_nodes_match(&owned_shared, &ts, &borrowed, &tb, Some(&taffy_s), Some(&taffy_b));
    assert_nodes_match(&owned, &to, &borrowed, &tb, Some(&taffy_o), Some(&taffy_b));

    let by_key = |k: &str| owned.iter().find(|n| n.key.as_deref() == Some(k)).unwrap();
    for (k, ef, eo, et) in [
        ("unset", false, false, None),
        ("frame", true, false, None),
        ("frame-spring", true, false, None),
        ("opac", false, true, None),
        ("opac-spring", false, true, None),
        ("both", true, true, None),
        ("combo", true, true, Some(crate::Transition::none())),
        ("to-instant", true, false, None),
    ] {
        let n = by_key(k);
        assert!(n.cold.0.is_none(), "{k}: instant motion must allocate neither NodeExtra nor NodeCold");
        assert_eq!(n.has_inline_frame_motion(), ef, "{k}: frame flag");
        assert_eq!(n.has_inline_opacity_motion(), eo, "{k}: opacity flag");
        assert_eq!(n.frame_motion(), ef.then_some(Anim::INSTANT), "{k}: frame_motion()");
        assert_eq!(n.opacity_motion(), eo.then_some(Anim::INSTANT), "{k}: opacity_motion()");
        assert_eq!(n.transition(), et, "{k}: transition()");
    }

    let labeled = by_key("labeled");
    assert!(!labeled.cold.is_empty());
    assert!(labeled.cold.rare.is_empty(), "instant frame_motion alongside label must not allocate NodeRare");
    assert!(labeled.has_inline_frame_motion());
    assert_eq!(labeled.frame_motion(), Some(Anim::INSTANT));

    let traced = by_key("traced");
    assert!(!traced.cold.rare.is_empty());
    assert!(traced.cold.frame_motion.is_none());
    assert!(traced.cold.opacity_motion.is_none());
    assert_eq!(traced.frame_motion(), Some(Anim::INSTANT));
    assert_eq!(traced.opacity_motion(), Some(Anim::INSTANT));

    let nz = by_key("neg-zero");
    assert!(!nz.has_inline_frame_motion());
    assert_eq!(nz.frame_motion().unwrap().delay.to_bits(), (-0.0f32).to_bits());

    let to_custom = by_key("to-custom");
    assert!(!to_custom.has_inline_frame_motion());
    assert_eq!(to_custom.frame_motion(), Some(custom));

    let custom_node = by_key("custom");
    assert!(!custom_node.has_inline_frame_motion());
    assert!(!custom_node.has_inline_opacity_motion());
    assert_eq!(custom_node.frame_motion(), Some(custom));
    assert_eq!(custom_node.opacity_motion(), Some(custom));

    // Shared instant-motion `ElRare` borrows instead of cloning when `NodeRare` is needed.
    let empty_meta = || source::ColdMeta {
        custom_role: None, trace_namespace: None, text_wrap: None, memo: None,
        window_drag: crate::el::WindowDrag::None, ime_purpose: crate::ImePurpose::Normal, private_input: false,
        motion_overflow: None, hover_within_overflow: None, lang_overflow: None, font_synthesis: crate::text::FontSynthesis::ALL, calibrate_baseline: false,
        mirror: false, mirror_shadows: false, pixel_aspect: None, aspect_fit: None,
        input: None, focus: crate::cold::Cold::NONE, static_scale: 1.0, time_scale: 1.0,
        scroll_chrome: None,
    };
    let mut warm = el().frame_motion(Anim::INSTANT).opacity_motion(Anim::INSTANT).trace_name("row");
    drop(cold::pack_cold_owned(std::mem::take(&mut warm.cold), empty_meta()));
    let mut plain_el = el().trace_name("row");
    let plain_slot = std::mem::take(&mut plain_el.cold);
    let before = crate::tooling::test_alloc::allocs();
    let plain_packed = cold::pack_cold_owned(plain_slot, empty_meta());
    let plain_allocs = crate::tooling::test_alloc::allocs() - before;
    drop(plain_packed);
    let mut preset_el = el().frame_motion(Anim::INSTANT).opacity_motion(Anim::INSTANT).trace_name("row");
    let preset_slot = std::mem::take(&mut preset_el.cold);
    assert!(preset_slot.rare.strong_count() >= 2);
    let before = crate::tooling::test_alloc::allocs();
    let preset_packed = cold::pack_cold_owned(preset_slot, empty_meta());
    let preset_allocs = crate::tooling::test_alloc::allocs() - before;
    assert!(preset_packed.frame_motion.is_none());
    assert!(preset_packed.opacity_motion.is_none());
    assert_eq!(preset_allocs, plain_allocs);
    drop(preset_packed);

    // `plain_reuse` hits on unchanged instant-motion nodes and misses + bumps epoch on transitions.
    struct S { mode: u8, tick: u32 }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let custom = Anim::new(rune_motion::Curve::linear(0.25));
        let base = el().key("item").size(40.0, 20.0).fill(Color::WHITE);
        let item = match s.mode {
            1 => base.frame_motion(Anim::INSTANT),
            2 => base.opacity_motion(Anim::INSTANT),
            3 => base.frame_motion(Spring::NONE).opacity_motion(Anim::INSTANT),
            4 => base.frame_motion(custom).opacity_motion(custom),
            _ => base,
        };
        let dirty = el().key("dirty").size(if s.tick % 2 == 0 { 10.0 } else { 20.0 }, 10.0);
        col().key("root").size(200.0, 200.0).child(item).child(dirty)
    }
    let mut rt = crate::Runtime::new(S { mode: 1, tick: 0 }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut t = 0.0;
    fn item_of(rt: &crate::Runtime<S>) -> &Node {
        rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("item")).unwrap()
    }
    let mut step = |rt: &mut crate::Runtime<S>, next_mode: u8| -> (u64, u32) {
        plain_reuse::reset_plain_slot_reuse_hits();
        t += 1.0 / 60.0;
        rt.update(|s, tx| { tx.instant(); s.mode = next_mode; s.tick += 1; });
        rt.frame(t);
        (plain_reuse::plain_slot_reuse_hits(), item_of(rt).epoch)
    };

    let e1 = item_of(&rt).epoch;
    let (hits, e1_same) = step(&mut rt, 1);
    assert_eq!(hits, 1, "unchanged instant frame_motion must hit plain_reuse");
    assert_eq!(e1_same, e1);
    assert!(item_of(&rt).cold.0.is_none() && item_of(&rt).has_inline_frame_motion());

    let (hits, e2) = step(&mut rt, 2);
    assert_eq!(hits, 0, "frame -> opacity instant must miss plain_reuse");
    assert_ne!(e2, e1);
    assert!(item_of(&rt).cold.0.is_none() && !item_of(&rt).has_inline_frame_motion() && item_of(&rt).has_inline_opacity_motion());

    let (hits, e2_same) = step(&mut rt, 2);
    assert_eq!(hits, 1, "unchanged instant opacity_motion must hit plain_reuse");
    assert_eq!(e2_same, e2);

    let (hits, e3) = step(&mut rt, 3);
    assert_eq!(hits, 0);
    assert_ne!(e3, e2);
    assert!(item_of(&rt).cold.0.is_none() && item_of(&rt).has_inline_frame_motion() && item_of(&rt).has_inline_opacity_motion());

    let (hits, e3_same) = step(&mut rt, 3);
    assert_eq!(hits, 1, "unchanged instant frame+opacity must hit plain_reuse");
    assert_eq!(e3_same, e3);

    let (hits, e0) = step(&mut rt, 0);
    assert_eq!(hits, 0, "instant -> none must miss plain_reuse");
    assert_ne!(e0, e3);
    assert!(item_of(&rt).cold.0.is_none() && !item_of(&rt).has_inline_cold() && item_of(&rt).frame_motion().is_none() && item_of(&rt).opacity_motion().is_none());

    let (hits, e4) = step(&mut rt, 4);
    assert_eq!(hits, 0, "none -> custom must miss plain_reuse");
    assert_ne!(e4, e0);
    assert!(!item_of(&rt).has_inline_cold() && item_of(&rt).frame_motion() == Some(custom) && item_of(&rt).opacity_motion() == Some(custom));

    let (hits, e3_back) = step(&mut rt, 3);
    assert_eq!(hits, 0, "custom -> instant must miss plain_reuse");
    assert_ne!(e3_back, e4);
    assert!(item_of(&rt).cold.0.is_none() && item_of(&rt).has_inline_frame_motion() && item_of(&rt).has_inline_opacity_motion());
}

#[test]
fn memo_reuse_distinguishes_instant_and_negative_zero_delay() {
    let neg_zero = Anim { delay: -0.0, ..Anim::INSTANT };
    assert_eq!(neg_zero, Anim::INSTANT, "PartialEq treats -0.0 and +0.0 as equal");

    for (axis, start_instant) in [(0u8, true), (0u8, false), (1u8, true), (1u8, false)] {
        #[derive(Clone, Copy)]
        struct S { axis: u8, start_instant: bool, flip: bool }

        fn apply_axis(e: El, axis: u8, anim: Anim) -> El {
            if axis == 0 { e.frame_motion(anim) } else { e.opacity_motion(anim) }
        }
        fn view(s: &S, _: &mut Cx<S>) -> El {
            let axis = s.axis;
            let neg = Anim { delay: -0.0, ..Anim::INSTANT };
            let (base_anim, next_anim) = if s.start_instant { (Anim::INSTANT, neg) } else { (neg, Anim::INSTANT) };
            let base = crate::memo("card", 0u32, move || {
                apply_axis(el().size(40.0, 20.0).fill(Color::WHITE), axis, base_anim)
            });
            let card = if s.flip { apply_axis(base, axis, next_anim) } else { base };
            col().key("root").size(200.0, 100.0).child(card)
        }
        fn card_of(rt: &crate::Runtime<S>) -> &Node {
            rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("card")).unwrap()
        }
        let check = |rt: &crate::Runtime<S>, expect_inline: bool, label: &str| {
            let n = card_of(rt);
            let (is_inline, anim, boxed) = if axis == 0 {
                (n.has_inline_frame_motion(), n.frame_motion(), n.cold.frame_motion.as_deref().copied())
            } else {
                (n.has_inline_opacity_motion(), n.opacity_motion(), n.cold.opacity_motion.as_deref().copied())
            };
            assert_eq!(is_inline, expect_inline, "{label}: inline bit");
            let expected_bits = if expect_inline { 0.0f32.to_bits() } else { (-0.0f32).to_bits() };
            assert_eq!(anim.unwrap().delay.to_bits(), expected_bits, "{label}: delay bits");
            if expect_inline {
                assert!(boxed.is_none(), "{label}: inline instant must not stay boxed");
            } else {
                assert_eq!(boxed.unwrap().delay.to_bits(), (-0.0f32).to_bits(), "{label}: boxed -0.0");
            }
        };

        let mut rt = crate::Runtime::new(
            S { axis, start_instant, flip: false },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        check(&rt, start_instant, "initial");
        let e0 = card_of(&rt).epoch;

        rt.update(|s, tx| { s.flip = true; tx.instant(); });
        rt.frame(1.0 / 60.0);
        check(&rt, !start_instant, "flipped");
        let e1 = card_of(&rt).epoch;
        assert_ne!(e1, e0, "INSTANT <-> -0.0 on memo root must miss reuse and bump epoch");

        rt.update(|s, tx| { s.flip = false; tx.instant(); });
        rt.frame(2.0 / 60.0);
        check(&rt, start_instant, "restored");
        assert_ne!(card_of(&rt).epoch, e1, "restoring memo root motion must bump epoch");
    }
}
