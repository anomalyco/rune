//! Unit and parity tests for `PaintKeep` subtree reuse across isolating-layer opacity fades.

#[allow(unused_imports)]
use super::*;
use crate::render::NO_CLIP;
use crate::runtime::motion::props::P_HOVER;
use crate::runtime::paint::PaintSlotExt as _;
use crate::runtime::paint::inh::{
    CLIP_DEFAULT, Inh, InhCold, InhMod, StickyFrameTable, inh_base_key, mix_eff_opacity,
};
use crate::runtime::paint::pixel_snap::Glides;
use crate::{
    Color, Cx, Cycle, DotCycle, DotCycleDot, El, ElementInfo, Env, Runtime, ScrollSpec,
    SystemMaterial, TextStyle, col, el, row, text,
};
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

const DT: f64 = 1.0 / 60.0;
const DOT_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];
const SINGLE_DOT: &[DotCycleDot] = &[DotCycleDot {
    x: 8.0,
    y: 8.0,
    size: 2.0,
    radius: 0.5,
    still: 0.5,
    cycle: Some(Cycle { period: 1.0, phase: 0.0, stops: DOT_STOPS, still: 0.5, fps: 30.0 }),
}];

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn node_idx_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn subtree_range<S: 'static>(rt: &Runtime<S>, key: &str) -> (usize, usize) {
    let idx = node_idx_by_key(rt, key);
    let end = rt.paint.keep.or_init().recs[idx].end_from(idx);
    assert!(end > idx, "invalid subtree range for {key:?} ({idx}..{end})");
    (idx, end)
}

fn element_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

fn new_triple<S: Clone + 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    size: (f32, f32),
) -> (Runtime<S>, Runtime<S>, Runtime<S>) {
    let env = Env::new(true, 1.0);
    let mut strict = Runtime::new(state.clone(), view, size, env);
    let mut copy = Runtime::new(state.clone(), view, size, env);
    let mut fresh = Runtime::new(state, view, size, env);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.set_system_reduced_motion(false);
    }
    strict.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);
    (strict, copy, fresh)
}

fn step_triple<S: 'static>(
    strict: &mut Runtime<S>,
    copy: &mut Runtime<S>,
    fresh: &mut Runtime<S>,
    dt: f64,
) -> bool {
    let a = strict.frame(dt);
    let b = copy.frame(dt);
    fresh.paint.keep.or_insert().off_once = true;
    let c = fresh.frame(dt);
    a || b || c
}

fn assert_fade_parity<S: 'static>(
    copy: &mut Runtime<S>,
    fresh: &mut Runtime<S>,
    key_range: Option<(usize, usize)>,
    info_keys: &[&str],
    label: &str,
) {
    super::tests::assert_matches_fresh(copy, fresh, label);
    assert_eq!(copy.tree.live_len(), fresh.tree.live_len(), "{label}: node count");
    for (idx, _) in copy.tree.iter_slot_nodes() {
        let ch = copy.paint.inh_scratch[idx];
        let fh = fresh.paint.inh_scratch[idx];
        assert_eq!(
            ch.opacity.to_bits(),
            fh.opacity.to_bits(),
            "{label}: node {idx} opacity mismatch ({} vs {})",
            ch.opacity,
            fh.opacity,
        );
        assert!(
            copy.paint.inh_mod_of(&ch).eq_bits(fresh.paint.inh_mod_of(&fh)),
            "{label}: node {idx} inh_mod mismatch",
        );
    }
    if let Some((start, end)) = key_range {
        let ck = copy.paint.keep.or_init();
        let fk = fresh.paint.keep.or_init();
        for idx in start..end {
            assert_eq!(ck.shift[idx].inh_base, fk.shift[idx].inh_base, "{label}: inh_base[{idx}]");
            assert_eq!(ck.recs[idx].inh, fk.recs[idx].inh, "{label}: inh[{idx}]");
        }
    }
    for &key in info_keys {
        let ce = element_by_key(copy, key);
        let fe = element_by_key(fresh, key);
        assert_eq!(ce.opacity.to_bits(), fe.opacity.to_bits(), "{label}: ElementInfo {key:?}");
    }
}

#[test]
fn stationary_isolating_opacity_fade_reuses_subtree() {
    let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    #[derive(Clone, Copy)]
    struct State {
        alpha: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let content = col()
            .key("content")
            .w(280.0)
            .gap(4.0)
            .child(el().key("r1").size(80.0, 20.0).fill(rgb(0.2, 0.5, 0.8)))
            .child(text("Heading").key("t1").font(TextStyle::new(14.0, 600.0)).color(Color::WHITE))
            .child(
                col()
                    .key("tbl")
                    .w(200.0)
                    .clip_corners([6.0, 6.0, 2.0, 2.0])
                    .fill(rgb(0.15, 0.17, 0.22))
                    .child(
                        text("Cell").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE),
                    ),
            )
            .child(
                row()
                    .key("hov")
                    .w(180.0)
                    .h(20.0)
                    .fill(rgb(0.2, 0.2, 0.25))
                    .hover(rgb(0.35, 0.35, 0.45))
                    .child(el().size(12.0, 12.0).fill(Color::WHITE)),
            );
        col().size(320.0, 240.0).child(
            col().key("fade").w(300.0).h(220.0).opacity(s.alpha).child(content),
        )
    }

    let (mut strict, mut copy, mut fresh) = new_triple(State { alpha: 0.1 }, view, (320.0, 240.0));
    step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
    let keys = ["content", "r1", "t1", "tbl", "hov"];

    for alpha in [0.3_f32, 0.7, 1.0, 0.5, 0.1] {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|st, tx| {
                st.alpha = alpha;
                tx.instant();
            });
        }
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
        assert_eq!(strict.paint_keep_mismatches(), 0, "alpha={alpha}: strict mismatch");
        let range = subtree_range(&copy, "content");
        #[cfg(debug_assertions)]
        {
            let ci = node_idx_by_key(&strict, "content");
            let plan = strict.paint.keep.or_init().verify_shift[ci]
                .unwrap_or_else(|| panic!("alpha={alpha}: expected content fade reuse"));
            assert_ne!(plan.eff_opacity_base_xor, 0, "alpha={alpha}: expected eff_opacity xor");
        }
        assert!(copy.paint_keep_last_kept() >= range.1 - range.0, "alpha={alpha}: kept count");
        assert!(
            copy.paint.inh_mods.len() <= fresh.paint.inh_mods.len() && copy.paint.inh_mods.len() <= 2,
            "alpha={alpha}: inh_mods grew to {}",
            copy.paint.inh_mods.len(),
        );
        assert_fade_parity(&mut copy, &mut fresh, Some(range), &keys, &format!("alpha={alpha}"));
    }
}

#[test]
fn presence_entrance_fade_reuses_with_unit_hit_opacity() {
    let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        if *open {
            col().key("viewer").size(320.0, 240.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("md_root").w(300.0).gap(4.0).children((0..6).map(|i| {
                    row()
                        .key(format!("p-{i}"))
                        .size(280.0, 20.0)
                        .fill(rgb(0.2, 0.25, 0.3))
                        .child(
                            text(format!("Line {i}"))
                                .font(TextStyle::new(12.0, 400.0))
                                .color(Color::WHITE),
                        )
                })),
            )
        } else {
            col().key("start").size(320.0, 240.0).child(text("Start").key("st"))
        }
    }

    let (mut strict, mut copy, mut fresh) = new_triple(false, view, (320.0, 240.0));
    step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
    for _ in 0..4 {
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
    }
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|open, _| *open = true);
    }

    let mut saw_unit_hit_fade = false;
    let mut copied_frames = 0usize;
    #[cfg(debug_assertions)]
    let mut reused_frames = 0usize;
    for f in 0..45 {
        let busy = step_triple(&mut strict, &mut copy, &mut fresh, DT);
        assert_eq!(strict.paint_keep_mismatches(), 0, "frame={f}: strict mismatch");
        let vi = node_idx_by_key(&copy, "viewer");
        let vh = copy.paint.inh_scratch[vi];
        let vmod = *copy.paint.inh_mod_of(&vh);
        let range = subtree_range(&copy, "md_root");
        let fading = vh.opacity > contain::EFF_OPACITY_MIN && vh.opacity < 0.99;
        if fading && vmod.hit_opacity.to_bits() == 1.0_f32.to_bits() {
            saw_unit_hit_fade = true;
        }
        if fading && copy.paint_keep_last_kept() >= range.1 - range.0 {
            copied_frames += 1;
        }
        #[cfg(debug_assertions)]
        {
            let mi = node_idx_by_key(&strict, "md_root");
            if strict.paint.keep.or_init().verify_shift[mi]
                .is_some_and(|p| p.eff_opacity_base_xor != 0)
            {
                reused_frames += 1;
            }
        }
        assert_fade_parity(&mut copy, &mut fresh, Some(range), &["md_root", "p-0"], &format!("enter-{f}"));
        if f >= 3 && vh.opacity == 1.0 && !busy {
            break;
        }
    }
    assert!(saw_unit_hit_fade, "expected viewer entering fade with hit_opacity == 1.0");
    assert!(copied_frames >= 1, "expected kept copy during presence entrance fade");
    #[cfg(debug_assertions)]
    assert!(reused_frames >= 1, "expected eff_opacity shift reuse during presence entrance fade");
}

#[test]
fn scrolling_while_fading_reuses_and_coalesces_siblings() {
    let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    #[derive(Clone, Copy)]
    struct State {
        alpha: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let list = col()
            .key("list")
            .w(240.0)
            .child(el().key("sticky-hdr").size(240.0, 20.0).fill(rgb(0.1, 0.1, 0.15)).sticky_top(0.0))
            .children((0..30).map(|i| {
                col()
                    .key(format!("row-{i}"))
                    .size(240.0, 24.0)
                    .fill(rgb(0.2, 0.3, 0.4))
                    .child(el().size(40.0, 12.0).fill(Color::WHITE))
            }));
        col().size(280.0, 220.0).child(
            col().key("fade").size(260.0, 200.0).opacity(s.alpha).child(
                col().key("vp").size(260.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(list),
            ),
        )
    }

    let (mut strict, mut copy, mut fresh) = new_triple(State { alpha: 0.15 }, view, (280.0, 220.0));
    step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
    step_triple(&mut strict, &mut copy, &mut fresh, DT);

    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|st, tx| {
            st.alpha = 0.45;
            tx.scroll_to_instant("vp", 0.0, 48.0);
            tx.instant();
        });
    }
    reset_shifted_sibling_bulk_copy_stats();
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    let (bulk_copies, _) = shifted_sibling_bulk_copy_stats();
    assert_eq!(strict.paint_keep_mismatches(), 0, "instant scroll+fade mismatch");
    {
        let ck = copy.paint.keep.or_init();
        assert!(ck.last_kept > ck.unshifted_kept, "expected shifted hits on scroll+fade");
    }
    assert!(bulk_copies > 0, "expected shifted sibling coalescing on scroll+fade");
    let r5 = subtree_range(&copy, "row-5");
    assert_fade_parity(&mut copy, &mut fresh, Some(r5), &["row-5"], "scroll-instant");

    let mut wheel_shifted = false;
    for alpha in [0.55_f32, 0.65, 0.75, 0.85] {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.wheel(130.0, 100.0, -48.0);
            r.update(|st, tx| {
                st.alpha = alpha;
                tx.instant();
            });
        }
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
        assert_eq!(strict.paint_keep_mismatches(), 0, "wheel alpha={alpha}: mismatch");
        let ck = copy.paint.keep.or_init();
        if ck.last_kept > ck.unshifted_kept {
            wheel_shifted = true;
        }
        assert_fade_parity(&mut copy, &mut fresh, None, &["row-8"], &format!("wheel-{alpha}"));
    }
    assert!(wheel_shifted, "expected shifted reuse during wheel scroll + fade");
}

#[test]
fn fade_keep_rejects_sensitive_and_threshold_cases() {
    let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    #[derive(Clone, Copy, Debug)]
    enum Bad {
        OwnOpacityHalf,
        OwnOpacityZero,
        LayerOpacity,
        PaintAlpha,
        GroupOpacity,
        DotCycle,
        BackdropBlur,
        Material,
        Cache,
        Looping,
        Raised,
    }
    #[derive(Clone, Copy)]
    struct State {
        alpha: f32,
        bad: Bad,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let bad_el = match s.bad {
            Bad::OwnOpacityHalf => el().size(20.0, 20.0).fill(Color::WHITE).opacity(0.5),
            Bad::OwnOpacityZero => el().size(20.0, 20.0).fill(Color::WHITE).opacity(0.0),
            Bad::LayerOpacity => el().size(20.0, 20.0).fill(Color::WHITE).layer_opacity(0.8),
            Bad::PaintAlpha => el().size(20.0, 20.0).fill(Color::WHITE).dim(0.5),
            Bad::GroupOpacity => col()
                .hover_group()
                .size(40.0, 20.0)
                .child(el().size(20.0, 20.0).fill(Color::WHITE).group_opacity(0.0, 1.0)),
            Bad::DotCycle => el().size(16.0, 16.0).dot_cycle(DotCycle {
                view: 16.0,
                color: Color::WHITE,
                fps: 30.0,
                dots: SINGLE_DOT,
                essential: false,
            }),
            Bad::BackdropBlur => el().size(20.0, 20.0).backdrop_blur(4.0).fill(Color::WHITE),
            Bad::Material => el().size(20.0, 20.0).system_material(SystemMaterial::Popover),
            Bad::Cache => el().size(20.0, 20.0).fill(Color::WHITE).cache(),
            Bad::Looping => el()
                .size(20.0, 20.0)
                .fill(Color::WHITE)
                .looping(rune_motion::LoopSpec::rotation(1.0)),
            Bad::Raised => {
                el().raise().size(20.0, 20.0).child(el().size(10.0, 10.0).fill(Color::WHITE))
            }
        };
        let plain = col()
            .key("plain")
            .size(80.0, 20.0)
            .fill(rgb(0.2, 0.4, 0.6))
            .child(el().key("plain-child").size(20.0, 10.0).fill(Color::WHITE));
        col().size(240.0, 160.0).child(
            col()
                .key("fade")
                .size(220.0, 140.0)
                .gap(4.0)
                .opacity(s.alpha)
                .child(col().key("bad").child(bad_el))
                .child(plain),
        )
    }

    // 1. Threshold crossings (<= 1/512) must reject reuse cleanly.
    for (from, to) in [(0.0005_f32, 0.5_f32), (0.0, 0.2)] {
        let (mut strict, mut copy, mut fresh) =
            new_triple(State { alpha: from, bad: Bad::OwnOpacityHalf }, view, (240.0, 160.0));
        step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|st, tx| {
                st.alpha = to;
                tx.instant();
            });
        }
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
        assert_eq!(strict.paint_keep_mismatches(), 0, "threshold {from}->{to}");
        #[cfg(debug_assertions)]
        {
            let pi = node_idx_by_key(&strict, "plain");
            assert!(strict.paint.keep.or_init().verify_shift[pi].is_none(), "{from}->{to}");
        }
        assert_fade_parity(&mut copy, &mut fresh, None, &["plain"], &format!("thr-{from}-{to}"));
    }

    // 2. Each sensitive child rejects `bad` while sibling `plain` still reuses.
    for bad in [
        Bad::OwnOpacityHalf,
        Bad::OwnOpacityZero,
        Bad::LayerOpacity,
        Bad::PaintAlpha,
        Bad::GroupOpacity,
        Bad::DotCycle,
        Bad::BackdropBlur,
        Bad::Material,
        Bad::Cache,
        Bad::Looping,
        Bad::Raised,
    ] {
        let (mut strict, mut copy, mut fresh) =
            new_triple(State { alpha: 0.3, bad }, view, (240.0, 160.0));
        step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|st, tx| {
                st.alpha = 0.7;
                tx.instant();
            });
        }
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
        assert_eq!(strict.paint_keep_mismatches(), 0, "{bad:?}: strict mismatch");
        #[cfg(debug_assertions)]
        {
            let bi = node_idx_by_key(&strict, "bad");
            let pi = node_idx_by_key(&strict, "plain");
            assert!(strict.paint.keep.or_init().verify_shift[bi].is_none(), "{bad:?}: bad reused");
            assert!(
                strict.paint.keep.or_init().verify_shift[pi]
                    .is_some_and(|p| p.eff_opacity_base_xor != 0),
                "{bad:?}: plain sibling should still reuse",
            );
        }
        assert_fade_parity(&mut copy, &mut fresh, None, &["plain"], &format!("bad-{bad:?}"));
    }

    // 3. Actively hovered `hover_owner` rejects reuse while plain sibling reuses.
    fn hover_view(alpha: &f32, _: &mut Cx<f32>) -> El {
        col().size(240.0, 160.0).child(
            col()
                .key("fade")
                .size(220.0, 140.0)
                .gap(4.0)
                .opacity(*alpha)
                .child(row().key("hov").size(60.0, 32.0).fill(rgb(0.2, 0.2, 0.2)).hover(rgb(0.8, 0.2, 0.2)))
                .child(
                    col()
                        .key("plain")
                        .size(60.0, 24.0)
                        .fill(rgb(0.2, 0.4, 0.6))
                        .child(el().key("plain-child").size(20.0, 10.0).fill(Color::WHITE)),
                ),
        )
    }
    let (mut strict, mut copy, mut fresh) = new_triple(0.3_f32, hover_view, (240.0, 160.0));
    step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
    let hr = element_by_key(&strict, "hov").rect;
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_move(hr[0] + hr[2] * 0.5, hr[1] + hr[3] * 0.5);
    }
    for _ in 0..10 {
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
    }
    let hov_id = strict.tree.node(node_idx_by_key(&strict, "hov")).id;
    assert!(strict.scene.get(hov_id, P_HOVER).unwrap_or(0.0) > 0.0, "expected active hover");
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|a, tx| {
            *a = 0.7;
            tx.instant();
        });
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert_eq!(strict.paint_keep_mismatches(), 0, "active hover mismatch");
    #[cfg(debug_assertions)]
    {
        let hi = node_idx_by_key(&strict, "hov");
        let pi = node_idx_by_key(&strict, "plain");
        assert!(strict.paint.keep.or_init().verify_shift[hi].is_none(), "active hover reused");
        assert!(strict.paint.keep.or_init().verify_shift[pi].is_some(), "plain sibling reused");
    }

    // 4. Non-isolated parent (`paint_opacity < 1.0`) is rejected directly.
    {
        let k = strict.paint.keep.or_init();
        let old_ph = Inh { opacity: 0.3, ..Inh::default() };
        let pinh = Inh { opacity: 0.7, ..Inh::default() };
        let pmod = InhMod { paint_opacity: 0.5, hit_opacity: 0.7, ..InhMod::DEFAULT };
        assert!(!contain::eff_opacity_transition_ok(
            k, ShiftRec::default(), 0, 1, old_ph, old_ph, pinh, &pinh, &pmod, &InhCold::DEFAULT,
        ));
    }

    // 5. `prev_inh_mods_mutated == true` rejects reuse across a fade.
    let (mut strict, mut copy, mut fresh) =
        new_triple(State { alpha: 0.3, bad: Bad::OwnOpacityHalf }, view, (240.0, 160.0));
    step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
    let pci = node_idx_by_key(&strict, "plain-child");
    strict.core_mut().paint.update_inh_mod_at_anim(pci, |m| m.hit_opacity = 0.25);
    copy.core_mut().paint.update_inh_mod_at_anim(pci, |m| m.hit_opacity = 0.25);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|st, tx| {
            st.alpha = 0.7;
            tx.instant();
        });
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert_eq!(strict.paint_keep_mismatches(), 0, "mutated inh_mods mismatch");
    #[cfg(debug_assertions)]
    {
        let pi = node_idx_by_key(&strict, "plain");
        assert!(strict.paint.keep.or_init().verify_shift[pi].is_none(), "mutated mods reused");
    }
    assert_fade_parity(&mut copy, &mut fresh, None, &["plain"], "mutated-mods");
}

#[test]
fn mix_eff_opacity_xor_invariance() {
    assert_eq!(mix_eff_opacity(1.0, 1.0), 0);
    let m_enter = mix_eff_opacity(0.5, 1.0);
    let m_both = mix_eff_opacity(0.5, 0.5);
    assert_ne!(m_enter, 0);
    assert_ne!(m_both, 0);
    assert_ne!(m_enter, m_both);

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("p").size(100.0, 100.0).child(el().key("c").size(10.0, 10.0))
    }
    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let ci = node_idx_by_key(&rt, "c");
    assert_eq!(rt.tree.node(ci).parent(), Some(0));

    let glides = Glides::default();
    let mut sticky = StickyFrameTable::new();
    sticky.prepare(rt.tree.live_len());
    sticky.set(0, [10.0, 200.0, 0.0, 0.0, 0.0, 300.0, 0.0, 0.0]);
    assert_ne!(sticky.raw_idx(0), 0);

    let clips = (NO_CLIP, NO_CLIP);
    let (_, base_plain) = super::super::scan::inh_keys_for_in(
        &rt.tree, false, &sticky, &glides, ci, &Inh::default(), &InhMod::DEFAULT, clips,
        &InhCold::DEFAULT, true,
    );
    let (_, base_sticky) = super::super::scan::inh_keys_for_in(
        &rt.tree, true, &sticky, &glides, ci, &Inh::default(), &InhMod::DEFAULT, clips,
        &InhCold::DEFAULT, true,
    );
    assert_ne!(base_plain, base_sticky);

    for (has_sticky, base_one) in [(false, base_plain), (true, base_sticky)] {
        for (op, hop) in [(0.5_f32, 1.0_f32), (0.5, 0.5), (0.14, 1.0), (0.8, 0.3)] {
            let p = Inh { opacity: op, ..Inh::default() };
            let m = InhMod { hit_opacity: hop, ..InhMod::DEFAULT };
            let (_, base) = super::super::scan::inh_keys_for_in(
                &rt.tree, has_sticky, &sticky, &glides, ci, &p, &m, clips,
                &InhCold::DEFAULT, true,
            );
            assert_eq!(base, base_one ^ mix_eff_opacity(op, hop));
            if !has_sticky {
                assert_eq!(base, inh_base_key(&p, &m, &InhCold::DEFAULT, true));
            }
        }
        let p_a = Inh { opacity: 0.14, ..Inh::default() };
        let m_a = InhMod { hit_opacity: 1.0, ..InhMod::DEFAULT };
        let p_b = Inh { opacity: 0.8, ..Inh::default() };
        let m_b = InhMod { hit_opacity: 0.3, ..InhMod::DEFAULT };
        let (_, ba) = super::super::scan::inh_keys_for_in(
            &rt.tree, has_sticky, &sticky, &glides, ci, &p_a, &m_a, clips,
            &InhCold::DEFAULT, true,
        );
        let (_, bb) = super::super::scan::inh_keys_for_in(
            &rt.tree, has_sticky, &sticky, &glides, ci, &p_b, &m_b, clips,
            &InhCold::DEFAULT, true,
        );
        assert_eq!(ba ^ mix_eff_opacity(0.14, 1.0) ^ mix_eff_opacity(0.8, 0.3), bb);
    }
}

fn assert_own_inh_handle_invariant<S: 'static>(rt: &Runtime<S>, label: &str) {
    let k = rt.paint.keep.or_init();
    for (idx, n) in rt.tree.walk_nodes() {
        let h = rt.paint.inh_scratch[idx];
        let differs = match n.parent() {
            Some(p) => {
                let ph = rt.paint.inh_scratch[p];
                h.cold != ph.cold || h.clip_id != ph.clip_id || h.mod_id != ph.mod_id
            }
            None => h.cold != 0 || h.clip_id != CLIP_DEFAULT || h.mod_id != 0,
        };
        if differs {
            let mut cur = Some(idx);
            while let Some(c) = cur {
                if k.recs[c].keep() {
                    assert_ne!(
                        k.shift[c].extra_flags & HAS_OWN_INH_HANDLE,
                        0,
                        "{label}: keepable node {c} (ancestor of {idx}) missing HAS_OWN_INH_HANDLE",
                    );
                }
                cur = rt.tree.node(c).parent();
            }
        }
    }
}

#[test]
fn mixed_card_scroll_and_fade_rebase_parity() {
    let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    #[derive(Clone, Copy)]
    struct State {
        alpha: f32,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let list = col().key("list").w(280.0).gap(4.0).children((0..20).map(|i| {
            let bg = if i == 0 && s.tick % 2 == 1 { rgb(0.22, 0.18, 0.24) } else { rgb(0.14, 0.16, 0.20) };
            let chips = row().key(format!("chips-{i}")).h(18.0).gap(4.0).children((0..2).map(|c| {
                row()
                    .key(format!("chip-{i}-{c}"))
                    .size(56.0, 18.0)
                    .fill(rgb(0.20, 0.22, 0.28))
                    .hover(rgb(0.32, 0.36, 0.48))
                    .on_press(|_: &mut State| {})
                    .child(el().size(8.0, 8.0).fill(Color::WHITE))
            }));
            let code = col()
                .key(format!("code-{i}"))
                .size(240.0, 22.0)
                .clip_rounded(6.0)
                .fill(rgb(0.10, 0.12, 0.16))
                .child(text(format!("let x = {i};")).font(TextStyle::new(11.0, 400.0)).color(Color::WHITE));
            let plain = col()
                .key(format!("plain-{i}"))
                .size(240.0, 18.0)
                .child(
                    row()
                        .key(format!("plain-inner-{i}"))
                        .size(240.0, 18.0)
                        .gap(4.0)
                        .child(el().size(10.0, 10.0).fill(rgb(0.4, 0.5, 0.6)))
                        .child(el().size(10.0, 10.0).fill(rgb(0.6, 0.5, 0.4)))
                        .child(text(format!("note {i}")).font(TextStyle::new(11.0, 400.0)).color(Color::WHITE)),
                );
            col()
                .key(format!("card-{i}"))
                .size(280.0, 80.0)
                .padding(6.0)
                .gap(4.0)
                .radius(6.0)
                .fill(bg)
                .border(1.0, Color::WHITE.alpha(0.1))
                .child(chips)
                .child(code)
                .child(plain)
        }));
        col().size(320.0, 340.0).child(
            col().key("fade").size(300.0, 320.0).opacity(s.alpha).child(
                col()
                    .key("vp")
                    .size(300.0, 320.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .clip_fade(0.0, 8.0, 0.0, 8.0)
                    .child(list),
            ),
        )
    }

    let (mut strict, mut copy, mut fresh) =
        new_triple(State { alpha: 0.25, tick: 0 }, view, (320.0, 340.0));
    step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert!(!strict.tree.has_sticky, "plain subtree test must not enable sticky");

    #[cfg(debug_assertions)]
    let (mut prev_y, mut prev_alpha) = (0.0_f32, 0.25_f32);
    let card_flags = INNER_HOVER | INNER_ROUND | INNER_CLIP;
    let plain_forbidden = INNER_CLIP | INNER_HOVER | HAS_LAYER | INNER_ROUND;
    for (step, (scroll_y, alpha, mutate_mods)) in [
        (24.0_f32, 0.25_f32, false),
        (48.0, 0.55, false),
        (24.0, 0.85, false),
        (48.0, 0.40, false),
        (48.0, 0.70, false),
        (24.0, 0.70, true),
    ]
    .into_iter()
    .enumerate()
    {
        if mutate_mods {
            let p1_s = node_idx_by_key(&strict, "plain-1");
            let p1_c = node_idx_by_key(&copy, "plain-1");
            strict.core_mut().paint.update_inh_mod_at_anim(p1_s, |_| {});
            copy.core_mut().paint.update_inh_mod_at_anim(p1_c, |_| {});
        }
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|st, tx| {
                st.tick += 1;
                st.alpha = alpha;
                tx.scroll_to_instant("vp", 0.0, scroll_y);
                tx.instant();
            });
        }
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
        let label = format!("step={step} y={scroll_y} alpha={alpha} mut={mutate_mods}");
        assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict mismatch");
        let card1 = node_idx_by_key(&copy, "card-1");
        let card10 = node_idx_by_key(&copy, "card-10");
        let plain1 = node_idx_by_key(&copy, "plain-1");
        let plain_inner1 = node_idx_by_key(&copy, "plain-inner-1");
        let plain10 = node_idx_by_key(&copy, "plain-10");
        let plain_inner10 = node_idx_by_key(&copy, "plain-inner-10");
        #[cfg(debug_assertions)]
        {
            let sk = strict.paint.keep.or_init();
            let p_vis = sk.verify_shift[node_idx_by_key(&strict, "card-1")]
                .unwrap_or_else(|| panic!("{label}: expected card-1 shift"));
            let p_off = sk.verify_shift[node_idx_by_key(&strict, "card-10")]
                .unwrap_or_else(|| panic!("{label}: expected card-10 shift"));
            assert!(p_vis.mode == ShiftMode::Visible, "{label}: card-1 not visible shift");
            if prev_y != scroll_y {
                assert!(p_off.mode == ShiftMode::Offscreen, "{label}: card-10 not offscreen shift");
            }
            if prev_alpha.to_bits() != alpha.to_bits() {
                assert_ne!(p_vis.eff_opacity_base_xor, 0, "{label}: card-1 missing fade xor");
                assert_ne!(p_off.eff_opacity_base_xor, 0, "{label}: card-10 missing fade xor");
            }
        }
        let list_range = subtree_range(&copy, "list");
        // Visible framed `card-1` records `snap_parent`; unframed `plain-1` clears it to `None`
        // (`finish.rs`), so `plain-1` legitimately sets `HAS_OWN_INH_HANDLE` while `plain-inner-1`
        // (and offscreen `plain-10` / `plain-inner-10`) inherit their parent handles verbatim.
        assert!(copy.paint.inh_cold_of(&copy.paint.inh_scratch[card1]).snap_parent.is_some(), "{label}: card-1 snap_parent");
        assert!(copy.paint.inh_cold_of(&copy.paint.inh_scratch[plain1]).snap_parent.is_none(), "{label}: plain-1 snap_parent");
        assert_eq!(copy.paint.inh_scratch[plain_inner1].cold, copy.paint.inh_scratch[plain1].cold, "{label}: plain-inner-1 cold");
        {
            let (ck, fk) = (copy.paint.keep.or_init(), fresh.paint.keep.or_init());
            assert!(ck.last_kept > ck.unshifted_kept, "{label}: expected shifted copies");
            assert_eq!(ck.shift[card1].flags & card_flags, card_flags, "{label}: card-1 flags");
            assert_eq!(ck.shift[card10].flags & card_flags, card_flags, "{label}: card-10 flags");
            assert_eq!(ck.shift[plain1].extra_flags & HAS_OWN_INH_HANDLE, fk.shift[plain1].extra_flags & HAS_OWN_INH_HANDLE, "{label}: plain-1 own inh");
            assert_eq!(ck.shift[plain1].flags & plain_forbidden, 0, "{label}: plain-1 flags");
            assert_eq!(ck.shift[plain_inner1].extra_flags & HAS_OWN_INH_HANDLE, 0, "{label}: plain-inner-1 own inh");
            assert_eq!(ck.shift[plain_inner1].flags & plain_forbidden, 0, "{label}: plain-inner-1 flags");
            assert_eq!(ck.shift[plain10].extra_flags & HAS_OWN_INH_HANDLE, 0, "{label}: plain-10 own inh");
            assert_eq!(ck.shift[plain_inner10].extra_flags & HAS_OWN_INH_HANDLE, 0, "{label}: plain-inner-10 own inh");
            assert_eq!(ck.shift[plain_inner10].flags & plain_forbidden, 0, "{label}: plain-inner-10 flags");
        }
        assert_fade_parity(
            &mut copy,
            &mut fresh,
            Some(list_range),
            &["card-1", "plain-1", "code-1", "chip-1-0"],
            &label,
        );
        for idx in list_range.0..list_range.1 {
            let ch = copy.paint.inh_scratch[idx];
            let fh = fresh.paint.inh_scratch[idx];
            assert!(
                copy.paint.inh_cold_of(&ch).eq_sans_clip_spill(fresh.paint.inh_cold_of(&fh)),
                "{label}: node {idx} inh_cold mismatch",
            );
            let (cc, cpc) = copy.paint.inh_clips_of(&ch);
            let (fc, fpc) = fresh.paint.inh_clips_of(&fh);
            assert_eq!(
                (cc.map(f32::to_bits), cpc.map(f32::to_bits)),
                (fc.map(f32::to_bits), fpc.map(f32::to_bits)),
                "{label}: node {idx} inh_clips mismatch",
            );
        }
        assert_own_inh_handle_invariant(&copy, &label);
        #[cfg(debug_assertions)]
        {
            (prev_y, prev_alpha) = (scroll_y, alpha);
        }
    }
}
#[test]
fn large_exiting_subtree_reuses_descendants_across_fade_and_restores_hits_on_reenter() {
    let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let body = if *open {
            col().key("viewer").size(320.0, 240.0).scroll(ScrollSpec { stick_bottom: false })
                .transition(crate::Transition::opacity())
                .child(col().key("md_root").w(300.0).gap(2.0).children((0..40).map(|i| {
                    row().key(format!("p-{i}")).size(280.0, 10.0).fill(rgb(0.2, 0.25, 0.3)).hit()
                        .child(el().key(format!("b-{i}")).size(12.0, 6.0).fill(Color::WHITE))
                })))
        } else {
            col().key("start").size(320.0, 240.0).child(el().key("st").size(16.0, 16.0).fill(Color::BLACK))
        };
        col().key("root").size(320.0, 240.0).child(body)
    }

    let assert_exit_info = |copy: &Runtime<bool>, fresh: &Runtime<bool>, label: &str| {
        for key in ["viewer", "md_root", "p-0"] {
            let find = |rt: &Runtime<bool>| {
                rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && e.exiting)
                    .unwrap_or_else(|| panic!("{label}: missing exiting element {key:?}"))
            };
            assert_eq!(find(copy).opacity.to_bits(), find(fresh).opacity.to_bits(), "{label}: ElementInfo {key:?}");
        }
    };

    let (mut strict, mut copy, mut fresh) = new_triple(true, view, (320.0, 240.0));
    step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
    step_triple(&mut strict, &mut copy, &mut fresh, DT);

    let (v_start, v_end) = subtree_range(&copy, "viewer");
    let viewer_ids: Vec<_> = (v_start..v_end).map(|i| copy.tree.node(i).id).collect();
    let p0_present = node_idx_by_key(&copy, "p-0");
    let p0_id = copy.tree.node(p0_present).id;
    let p0_own_present = super::super::scan::own_key(copy.core(), p0_present);
    assert!(copy.hit.hits.iter().any(|(id, _)| *id == p0_id), "p-0 must hit while present");

    // Frame t: swap large viewer (> 64 nodes) for a tiny 2-node placeholder.
    for r in [&mut strict, &mut copy, &mut fresh] { r.update(|open, _| *open = false); }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert!(!copy.scene.exiting().is_empty(), "viewer must animate its exit");
    let (vi, mi, p0_exit) = (node_idx_by_key(&copy, "viewer"), node_idx_by_key(&copy, "md_root"), node_idx_by_key(&copy, "p-0"));
    let range = subtree_range(&copy, "md_root");
    let limit = (copy.tree.live_len() / 4).max(64);
    assert!(range.1 - range.0 > limit, "exiting subtree ({}) must exceed scan limit ({limit})", range.1 - range.0);
    {
        let flags = &copy.paint.keep.or_init().scan_flags;
        assert_ne!(flags[vi] & super::super::SCAN_DYNAMIC_EXCL, 0, "exiting root must be excluded");
        assert_eq!(flags[mi] & super::super::SCAN_DYNAMIC_EXCL, 0, "exiting descendant must stay unmarked");
    }
    assert_ne!(super::super::scan::own_key(copy.core(), p0_exit), p0_own_present, "own_key bit 5 must flip on exit");
    assert_eq!(copy.paint_keep_last_kept(), 0, "exit-0 must repaint descendants after bit-5 flip");
    assert!(copy.hit.hits.iter().all(|(id, _)| !viewer_ids.contains(id)), "exit-0 must drop exiting hits");
    assert_eq!(strict.paint_keep_mismatches(), 0, "exit-0 strict mismatch");
    super::tests::assert_matches_fresh(&mut copy, &mut fresh, "exit-0");
    assert_exit_info(&copy, &fresh, "exit-0");

    // Frames t+1..: exiting descendants reuse PaintKeep across the isolating opacity fade.
    let mut copied_frames = 0usize;
    #[cfg(debug_assertions)]
    let mut reused_frames = 0usize;
    for f in 1..40 {
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
        assert!(!copy.scene.exiting().is_empty(), "exit-{f}: viewer finished before reuse");
        assert_eq!(strict.paint_keep_mismatches(), 0, "exit-{f}: strict mismatch");
        let vh = copy.paint.inh_scratch[node_idx_by_key(&copy, "viewer")];
        let range = subtree_range(&copy, "md_root");
        let label = format!("exit-{f}");
        assert_fade_parity(&mut copy, &mut fresh, Some(range), &[], &label);
        assert_exit_info(&copy, &fresh, &label);
        assert!(copy.hit.hits.iter().all(|(id, _)| !viewer_ids.contains(id)), "{label}: stale exiting hit");
        if vh.opacity > contain::EFF_OPACITY_MIN && vh.opacity < 0.99 && copy.paint_keep_last_kept() >= range.1 - range.0 {
            copied_frames += 1;
        }
        #[cfg(debug_assertions)]
        if strict.paint.keep.or_init().verify_shift[node_idx_by_key(&strict, "md_root")]
            .is_some_and(|p| p.eff_opacity_base_xor != 0)
        {
            reused_frames += 1;
        }
        if copied_frames >= 3 { break; }
    }
    assert!(copied_frames >= 1, "expected PaintKeep reuse of exiting descendants during fade");
    #[cfg(debug_assertions)]
    assert!(reused_frames >= 1, "expected eff_opacity shift reuse during exit fade");

    // Re-enter while still exiting: exit cancels, bit 5 flips back, and hits return immediately.
    for r in [&mut strict, &mut copy, &mut fresh] { r.update(|open, _| *open = true); }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    let p0_re = node_idx_by_key(&copy, "p-0");
    assert!(!copy.core().subtree_exiting(p0_re), "re-entered p-0 must leave exiting subtree");
    assert_eq!(super::super::scan::own_key(copy.core(), p0_re), p0_own_present, "own_key bit 5 must flip back");
    assert!(copy.hit.hits.iter().any(|(id, _)| *id == copy.tree.node(p0_re).id), "re-enter must restore hits");
    assert_eq!(strict.paint_keep_mismatches(), 0, "reenter strict mismatch");
    super::tests::assert_matches_fresh(&mut copy, &mut fresh, "reenter");
}

#[test]
fn exiting_subtree_blocks_cycle_fill_offset_and_direct_live_fill_slots() {
    use crate::{Live, ManualClock, Spring, Transition, Tween};
    use std::time::Duration;

    let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct State { open: bool, color: Color, tw: Tween<[f32; 2]>, live: Live<Color> }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().key("root").size(200.0, 140.0).fill(rgb(0.1, 0.1, 0.1));
        if s.open {
            root = root
                .child(
                    col().key("panel").size(160.0, 80.0).transition(Transition::opacity())
                        .child(el().key("swatch").size(40.0, 20.0).fill(s.color))
                        .child(el().key("mover").absolute(10.0, 30.0).size(40.0, 20.0).fill(rgb(0.2, 0.6, 0.9)).live_offset(&s.tw))
                        .child(el().key("pad").size(40.0, 20.0).fill(rgb(0.15, 0.15, 0.15))),
                )
                .child(
                    col().key("solo").size(60.0, 30.0).transition(Transition::opacity())
                        .child(el().key("lamp").size(32.0, 20.0).live_fill(&s.live)),
                );
        }
        root
    }

    let make = |strict: bool, copies: bool| {
        let state = State {
            open: true,
            color: rgb(0.2, 0.3, 0.8),
            tw: Tween::linear([0.0, 0.0], [40.0, 0.0], Duration::from_millis(400)),
            live: Live::new(rgb(0.3, 0.7, 0.4)),
        };
        let mut rt = Runtime::new(state, view, (200.0, 140.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.set_live_visible(true);
        rt.core_mut().wall_start = Some(crate::time::now());
        let mut clock = ManualClock::new(60.0);
        clock.seek(1.0);
        rt.core_mut().frame.set_test_clock(clock);
        if strict { rt.set_paint_keep_strict(true); }
        if copies { rt.set_paint_keep_copies(true); }
        rt.frame(0.0);
        rt
    };

    let (mut strict, mut copy, mut fresh) = (make(true, false), make(false, true), make(false, false));
    let seek = |rt: &mut Runtime<State>, t: f64| rt.core_mut().frame.test_clock_mut().expect("manual clock").seek(t);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.update(|s, tx| { s.color = rgb(0.9, 0.2, 0.2); tx.color_motion(Spring::new(0.8, 0.0)); });
        seek(r, 1.0 + DT);
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    for r in [&mut strict, &mut copy, &mut fresh] { r.update(|s, _| s.open = false); }

    for step in 0..4u32 {
        let t = 1.0 + f64::from(step + 2) * DT;
        for r in [&mut strict, &mut copy, &mut fresh] {
            seek(r, t);
            r.state.live.set(rgb(0.8, 0.2 + 0.1 * step as f32, 0.3));
        }
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
        assert!(!copy.scene.exiting().is_empty(), "step={step}: panel must still be exiting");
        let (pi, si, mi, li) = (
            node_idx_by_key(&copy, "panel"), node_idx_by_key(&copy, "swatch"),
            node_idx_by_key(&copy, "mover"), node_idx_by_key(&copy, "lamp"),
        );
        let core = copy.core(); assert!(core.subtree_exiting(si) && core.subtree_exiting(mi) && core.subtree_exiting(li));
        {
            let flags = &copy.paint.keep.or_init().scan_flags;
            assert_ne!(flags[pi] & super::super::SCAN_DYNAMIC_EXCL, 0);
            assert_eq!(flags[si] & super::super::SCAN_DYNAMIC_EXCL, 0);
            assert_eq!(flags[mi] & super::super::SCAN_DYNAMIC_EXCL, 0);
        }
        copy.core_mut().record_offset_slots([0.0, 0.0, 200.0, 140.0]);
        let k = copy.paint.keep.or_init();
        assert!(k.cycles.fill_slots.is_empty(), "step={step}: exiting fill slot must be rejected");
        assert!(k.cycles.offsets.is_empty(), "step={step}: exiting offset slot must be rejected");
        assert!(k.direct_fill_slots.is_empty(), "step={step}: exiting direct live_fill must be rejected");
        assert_eq!(strict.paint_keep_mismatches(), 0, "step={step}: strict mismatch");
        super::tests::assert_matches_fresh(&mut copy, &mut fresh, &format!("exit-cycle-{step}"));
    }
}
