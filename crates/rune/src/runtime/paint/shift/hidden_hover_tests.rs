//! Parity, hit-test, and fail-closed regression tests for `PaintKeep` shift reuse across resting
//! hidden `hover_owner` nodes (such as `IconButton::hover_group_pointer` wrapped in
//! `.group_opacity(0.0, 1.0)` inside a `SidebarItem` row).

#[allow(unused_imports)]
use super::*;
use crate::runtime::paint::PaintSlotExt as _;
use crate::{
    Anim, Color, Curve, Cx, Easing, El, ElementInfo, Env, Key, KeyEvent, Mods, Runtime,
    ScrollFade, ScrollSpec, TextStyle, WheelEvent, col, el, memo, row, text,
};

const DT: f64 = 1.0 / 60.0;
const VIEW_W: f32 = 260.0;
const VIEW_H: f32 = 400.0;
const ROW_H: f32 = 28.0;
const ROW_COUNT: usize = 24;
const GUTTER_X: f32 = 4.0;
const GUTTER_Y: f32 = 200.0;

#[derive(Clone)]
struct SidebarState {
    even_close_only: bool,
    fade_close: bool,
    focus_target_row: Option<usize>,
    closed: Vec<usize>,
}

impl SidebarState {
    fn new(even_close_only: bool, fade_close: bool, focus_target_row: Option<usize>) -> Self {
        Self { even_close_only, fade_close, focus_target_row, closed: Vec::new() }
    }
}

fn build_close_button<S: 'static>(
    idx: usize,
    fade_close: bool,
    focusable: bool,
    on_press: fn(&mut S, usize),
) -> El {
    let mut btn = row()
        .key(format!("close-{idx}"))
        .size(20.0, 20.0)
        .center()
        .absolute(0.0, 0.0)
        .hover_group_pointer()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .group_opacity(0.0, 1.0)
        .hover(Color::srgb_u8(64, 72, 88))
        .focusable(focusable)
        .on_press(move |st: &mut S| on_press(st, idx))
        .child(
            el().key(format!("glyph-{idx}"))
                .size(12.0, 12.0)
                .fill(Color::srgb_u8(168, 176, 190)),
        );
    if fade_close {
        let fade = Curve::tween(0.2, Easing::LINEAR);
        btn = btn.group_motion(fade, fade);
    }
    btn
}

fn push_sidebar_closed(st: &mut SidebarState, idx: usize) {
    st.closed.push(idx);
}

fn build_sidebar_row<S: 'static>(
    idx: usize,
    has_close: bool,
    fade_close: bool,
    focusable_row: bool,
    focusable_close: bool,
    on_close: fn(&mut S, usize),
) -> El {
    let mut slot = row().key(format!("slot-{idx}")).size(20.0, 20.0).center();
    if has_close {
        slot = slot.child(build_close_button(idx, fade_close, focusable_close, on_close));
    }
    row()
        .key(format!("row-{idx}"))
        .w_full()
        .h(ROW_H)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .hover_group()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .focusable(focusable_row)
        .fill(Color::srgb_u8(28, 32, 40))
        .hover(Color::srgb_u8(42, 48, 60))
        .child(
            text(format!("Item {idx}"))
                .font(TextStyle::new(12.0, 400.0))
                .color(Color::WHITE)
                .grow(1.0),
        )
        .child(slot)
}

fn sidebar_view(s: &SidebarState, _: &mut Cx<SidebarState>) -> El {
    let mut list = col().key("list").w_full().px(16.0);
    for i in 0..ROW_COUNT {
        let has_close = !s.even_close_only || i % 2 == 0;
        let focusable_row = s.focus_target_row.is_some_and(|t| i == t.saturating_sub(2));
        let focusable_close = has_close && s.focus_target_row == Some(i);
        list = list.child(build_sidebar_row(
            i,
            has_close,
            s.fade_close,
            focusable_row,
            focusable_close,
            push_sidebar_closed,
        ));
    }
    col().size(VIEW_W, VIEW_H).child(
        col()
            .key("vp")
            .size(VIEW_W, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(
                ScrollFade::strength(ROW_H)
                    .below_sticky()
                    .with_end(ScrollFade::strength(16.0)),
            )
            .child(list),
    )
}

fn node_idx_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn element_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

fn rect_center(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn contains_pt(edges: [f32; 4], (x, y): (f32, f32)) -> bool {
    x >= edges[0] && x <= edges[2] && y >= edges[1] && y <= edges[3]
}

fn new_triple<S: Clone + 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    size: (f32, f32),
    scale: f32,
) -> (Runtime<S>, Runtime<S>, Runtime<S>) {
    let env = Env::new(true, scale);
    let mut strict = Runtime::new(state.clone(), view, size, env);
    let mut copy = Runtime::new(state.clone(), view, size, env);
    let mut fresh = Runtime::new(state, view, size, env);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.set_wheel_glide(false);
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
) {
    strict.frame(dt);
    copy.frame(dt);
    fresh.paint.keep.or_insert().off_once = true;
    fresh.frame(dt);
}

fn scroll_notch<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32, dy: f32) {
    rt.wheel_event(WheelEvent::new(0.0, dy).at(x, y).notch(true));
}

fn assert_group_rect_parity<S: 'static>(copy: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    let pow2 = is_pow2_scale(copy.env.scale);
    assert_eq!(copy.tree.live_len(), fresh.tree.live_len(), "{label}: live node count differs");
    for (idx, _) in copy.tree.iter_slot_nodes() {
        let c1 = copy.paint.inh_cold_of(&copy.paint.inh_scratch[idx]).group_rect;
        let c2 = fresh.paint.inh_cold_of(&fresh.paint.inh_scratch[idx]).group_rect;
        let ok = c1 == c2 || (!pow2 && near_rect(c1, c2, c2, false));
        assert!(ok, "{label}: node {idx} group_rect diverged ({c1:?} vs {c2:?})");
    }
}

fn assert_full_parity<S: 'static>(
    strict: &Runtime<S>,
    copy: &mut Runtime<S>,
    fresh: &mut Runtime<S>,
    label: &str,
) {
    assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict verify mismatch");
    super::tests::assert_matches_fresh(copy, fresh, label);
    assert_group_rect_parity(copy, fresh, label);
}

fn warmup_sidebar_scroll(rt: &mut Runtime<SidebarState>, steps: usize) {
    rt.frame(0.0);
    for _ in 0..steps {
        scroll_notch(rt, GUTTER_X, GUTTER_Y, -ROW_H);
        rt.frame(DT);
    }
}

#[test]
fn sidebar_scroll_fade_reuses_resting_hidden_hover_owner_rows() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let (mut strict, mut copy, mut fresh) = new_triple(
            SidebarState::new(false, false, None),
            sidebar_view,
            (VIEW_W, VIEW_H),
            scale,
        );
        step_triple(&mut strict, &mut copy, &mut fresh, 0.0);

        let row8 = node_idx_by_key(&strict, "row-8");
        let close8 = node_idx_by_key(&strict, "close-8");
        let row22 = node_idx_by_key(&strict, "row-22");
        let row8_len = strict.paint.keep.or_init().recs[row8].end_from(row8) - row8;
        let want_flags = SHIFT_VIS | SHIFT_OFF | INNER_HOVER | INNER_GROUP_HIDDEN;
        assert_eq!(element_by_key(&strict, "close-8").opacity, 0.0, "scale={scale}: close-8 rests hidden");
        {
            let k = strict.paint.keep.or_init();
            assert_eq!(k.shift[close8].flags & want_flags, want_flags, "scale={scale}: close-8 shift flags");
            assert_eq!(k.shift[row8].flags & want_flags, want_flags, "scale={scale}: row-8 shift flags");
            assert!(k.recs[close8].layout_vis(), "scale={scale}: close-8 layout_vis");
            assert!(k.recs[row8].layout_vis(), "scale={scale}: row-8 layout_vis");
            assert_eq!(k.shift[row22].flags & (SHIFT_OFF | ANY_SEEN), SHIFT_OFF, "scale={scale}: row-22 offscreen SHIFT_OFF");
        }

        // Advance to offset 84 pt so both top (28 pt) and bottom (16 pt) scroll fades are active.
        for _ in 0..3 {
            for r in [&mut strict, &mut copy, &mut fresh] {
                scroll_notch(r, GUTTER_X, GUTTER_Y, -ROW_H);
            }
            step_triple(&mut strict, &mut copy, &mut fresh, DT);
        }

        for (step, delta) in [-ROW_H, -ROW_H, ROW_H].into_iter().enumerate() {
            let before_shifted = copy.paint.keep.or_init().stats.shifted_hits;
            for r in [&mut strict, &mut copy, &mut fresh] {
                scroll_notch(r, GUTTER_X, GUTTER_Y, delta);
            }
            step_triple(&mut strict, &mut copy, &mut fresh, DT);

            let label = format!("sidebar-scroll scale={scale} step={step}");
            assert_full_parity(&strict, &mut copy, &mut fresh, &label);
            {
                let ck = copy.paint.keep.or_init();
                assert!(
                    ck.stats.shifted_hits > before_shifted,
                    "{label}: expected shifted_hits to advance"
                );
                assert!(
                    ck.last_kept > ck.unshifted_kept && ck.last_kept >= 3 * row8_len,
                    "{label}: expected whole-row shift reuse for resting rows (kept={}, unshifted={}, row_len={row8_len})",
                    ck.last_kept,
                    ck.unshifted_kept,
                );
            }
            #[cfg(debug_assertions)]
            {
                let sk = strict.paint.keep.or_init();
                for key in ["row-8", "row-9", "row-10"] {
                    let idx = node_idx_by_key(&strict, key);
                    assert!(
                        sk.verify_shift[idx].is_some_and(|p| p.mode == ShiftMode::Visible),
                        "{label}: {key} must reuse via whole-row visible shift",
                    );
                }
                let off_idx = node_idx_by_key(&strict, "row-22");
                assert!(
                    sk.verify_shift[off_idx].is_some_and(|p| p.mode == ShiftMode::Offscreen),
                    "{label}: row-22 must reuse via offscreen shift",
                );
                let fade_edge_key = if step == 0 { "row-4" } else { "row-5" };
                let edge_idx = node_idx_by_key(&strict, fade_edge_key);
                assert!(
                    sk.verify_shift[edge_idx].is_none(),
                    "{label}: {fade_edge_key} crossing scroll_fade edge must fail closed",
                );
            }
        }
    }
}

#[test]
fn shifted_hidden_hover_same_frame_move_and_press_and_hover_reveal() {
    for scale in [1.0_f32, 2.0] {
        let make = || {
            let mut rt = Runtime::new(
                SidebarState::new(true, false, None),
                sidebar_view,
                (VIEW_W, VIEW_H),
                Env::new(true, scale),
            );
            rt.set_wheel_glide(false);
            rt.set_system_reduced_motion(false);
            rt.set_paint_keep_copies(true);
            warmup_sidebar_scroll(&mut rt, 3);
            rt
        };
        let mut rt_old = make();
        let mut rt_new = make();
        let before_rect = element_by_key(&rt_new, "close-8").rect;
        let before_shifted = rt_new.paint.keep.or_init().stats.shifted_hits;
        for r in [&mut rt_old, &mut rt_new] {
            scroll_notch(r, GUTTER_X, GUTTER_Y, -ROW_H);
            r.frame(DT);
        }
        let after_rect = element_by_key(&rt_new, "close-8").rect;
        assert!(
            (after_rect[1] - (before_rect[1] - ROW_H)).abs() < 1e-3,
            "scale={scale}: close-8 did not shift by -ROW_H ({before_rect:?} -> {after_rect:?})",
        );
        assert!(
            rt_new.paint.keep.or_init().stats.shifted_hits > before_shifted,
            "scale={scale}: expected shifted copy before hit-test",
        );
        assert_eq!(element_by_key(&rt_new, "close-8").opacity, 0.0, "scale={scale}: still hidden before move");

        let old_pt = rect_center(before_rect);
        let new_pt = rect_center(after_rect);
        let close8_id = rt_new.tree.node(node_idx_by_key(&rt_new, "close-8")).id;
        let close8_hit = rt_new
            .hit
            .hits
            .iter()
            .find(|&&(id, _)| id == close8_id)
            .map(|&(_, r)| r)
            .expect("shifted resting close-8 must retain a hit entry");
        assert!(contains_pt(close8_hit, new_pt), "scale={scale}: hit rect {close8_hit:?} missing {new_pt:?}");
        assert!(!contains_pt(close8_hit, old_pt), "scale={scale}: hit rect {close8_hit:?} still covers {old_pt:?}");

        // Same-frame move-and-press at the stale pre-scroll position misses (row-9 has no close button).
        rt_old.pointer_move(old_pt.0, old_pt.1);
        rt_old.pointer_down(old_pt.0, old_pt.1);
        rt_old.pointer_up(old_pt.0, old_pt.1);
        rt_old.frame(DT);
        assert!(
            rt_old.state.closed.is_empty(),
            "scale={scale}: press at old coordinates must miss, got {:?}",
            rt_old.state.closed,
        );

        // Same-frame move-and-press at the new scrolled position hits resting close-8 immediately.
        rt_new.pointer_move(new_pt.0, new_pt.1);
        rt_new.pointer_down(new_pt.0, new_pt.1);
        rt_new.pointer_up(new_pt.0, new_pt.1);
        rt_new.frame(DT);
        assert_eq!(rt_new.state.closed, vec![8], "scale={scale}: same-frame move+press must hit close-8");
        assert_eq!(element_by_key(&rt_new, "close-8").opacity, 1.0, "scale={scale}: close-8 revealed on hover");

        // Hovering another shifted row reveals its resting close button and pointer_leave hides it.
        assert_eq!(element_by_key(&rt_new, "close-6").opacity, 0.0);
        let row6 = element_by_key(&rt_new, "row-6").rect;
        rt_new.pointer_move(row6[0] + 40.0, row6[1] + row6[3] * 0.5);
        rt_new.frame(DT);
        assert_eq!(element_by_key(&rt_new, "close-6").opacity, 1.0, "scale={scale}: hovering row-6 reveals close-6");
        rt_new.pointer_leave();
        rt_new.frame(DT);
        assert_eq!(element_by_key(&rt_new, "close-6").opacity, 0.0, "scale={scale}: leaving hides close-6");
    }
}

#[test]
fn hidden_hover_animating_opacity_hover_and_focus_fail_closed() {
    // 1. Mid-fade `group_opacity` animating during scroll must fail closed with exact parity.
    let (mut strict, mut copy, mut fresh) = new_triple(
        SidebarState::new(false, true, None),
        sidebar_view,
        (VIEW_W, VIEW_H),
        1.0,
    );
    step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
    for _ in 0..3 {
        for r in [&mut strict, &mut copy, &mut fresh] {
            scroll_notch(r, GUTTER_X, GUTTER_Y, -ROW_H);
        }
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
    }
    let row8_r = element_by_key(&strict, "row-8").rect;
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_move(row8_r[0] + 40.0, row8_r[1] + row8_r[3] * 0.5);
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    let mid_op = element_by_key(&strict, "close-8").opacity;
    assert!(mid_op > 0.0 && mid_op < 1.0, "expected mid-fade group_opacity, got {mid_op}");
    for r in [&mut strict, &mut copy, &mut fresh] {
        scroll_notch(r, GUTTER_X, GUTTER_Y, -ROW_H);
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert_full_parity(&strict, &mut copy, &mut fresh, "animating-group-opacity");
    #[cfg(debug_assertions)]
    assert!(
        strict.paint.keep.or_init().verify_shift[node_idx_by_key(&strict, "row-8")].is_none(),
        "animating group_opacity row must fail closed during scroll",
    );

    // 2. Direct hover enter/scroll/leave and keyboard focus transition on close-8.
    let (mut strict, mut copy, mut fresh) = new_triple(
        SidebarState::new(false, false, Some(8)),
        sidebar_view,
        (VIEW_W, VIEW_H),
        1.0,
    );
    step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
    for _ in 0..3 {
        for r in [&mut strict, &mut copy, &mut fresh] {
            scroll_notch(r, GUTTER_X, GUTTER_Y, -ROW_H);
        }
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
    }
    // 2a. Pointer move followed by a wheel notch before painting re-arms `HAND_HOLD` (100 ms),
    // suppressing pending hover entry so `row-8` and `row-9` stay hidden with exact shift parity.
    let held_pt = rect_center(element_by_key(&strict, "close-8").rect);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_move(held_pt.0, held_pt.1);
        scroll_notch(r, GUTTER_X, GUTTER_Y, -ROW_H);
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert!(strict.pointer.hover_hold().held(), "wheel step after pointer move must arm hover hold");
    assert_eq!(element_by_key(&strict, "close-8").opacity, 0.0, "held hover keeps close-8 hidden");
    assert_eq!(element_by_key(&strict, "close-9").opacity, 0.0, "held hover keeps close-9 hidden");
    assert_full_parity(&strict, &mut copy, &mut fresh, "hover-held-scroll");

    // 2b. Advance past `HAND_HOLD` so hover hold expires, then dispatch wheel *before* pointer move
    // so `pointer_move` releases the hold and `row-8` genuinely flips 0.0 -> 1.0 on the scroll frame.
    let settle_frames =
        ((rune_runtime::runtime::scroll::nudge::HAND_HOLD + 0.05) / DT).ceil() as usize;
    for _ in 0..settle_frames {
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
    }
    assert!(!strict.pointer.hover_hold().held(), "hover hold must expire after HAND_HOLD");
    assert_eq!(element_by_key(&strict, "close-9").opacity, 1.0, "close-9 reveals once hold expires");
    assert_eq!(element_by_key(&strict, "close-8").opacity, 0.0, "close-8 still hidden before move");
    let close8_pt = rect_center(element_by_key(&strict, "close-8").rect);
    for r in [&mut strict, &mut copy, &mut fresh] {
        scroll_notch(r, GUTTER_X, GUTTER_Y, ROW_H);
        r.pointer_move(close8_pt.0, close8_pt.1);
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert!(strict.pointer.hover_hold().released(), "pointer move after wheel releases hover hold");
    assert_eq!(
        element_by_key(&strict, "close-8").opacity,
        1.0,
        "genuine hover enter must reveal close-8 on the scroll frame",
    );
    assert_full_parity(&strict, &mut copy, &mut fresh, "hover-enter-scroll");
    #[cfg(debug_assertions)]
    assert!(
        strict.paint.keep.or_init().verify_shift[node_idx_by_key(&strict, "row-8")].is_none(),
        "hover-entering row must fail closed on scroll frame",
    );

    // 2c. Scroll while steadily hovered (parity) and genuine hover-leave (1.0 -> 0.0) on scroll.
    let close8_pt = rect_center(element_by_key(&strict, "close-8").rect);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_move(close8_pt.0, close8_pt.1);
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert_eq!(element_by_key(&strict, "close-8").opacity, 1.0);
    for r in [&mut strict, &mut copy, &mut fresh] {
        scroll_notch(r, GUTTER_X, GUTTER_Y, -ROW_H);
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert_full_parity(&strict, &mut copy, &mut fresh, "hovered-scroll");

    let close8_pt = rect_center(element_by_key(&strict, "close-8").rect);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_move(close8_pt.0, close8_pt.1);
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert_eq!(element_by_key(&strict, "close-8").opacity, 1.0, "precondition: close-8 hovered");
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.pointer_leave();
        scroll_notch(r, GUTTER_X, GUTTER_Y, ROW_H);
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert_eq!(element_by_key(&strict, "close-8").opacity, 0.0, "hover leave hides close-8");
    assert_full_parity(&strict, &mut copy, &mut fresh, "hover-leave-scroll");
    #[cfg(debug_assertions)]
    assert!(
        strict.paint.keep.or_init().verify_shift[node_idx_by_key(&strict, "row-8")].is_none(),
        "hover-leaving row must fail closed on scroll frame",
    );

    // Tab moves focus to row-6 (only earlier focusable node), then close-8; verify reveal & scroll parity.
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        scroll_notch(r, GUTTER_X, GUTTER_Y, -ROW_H);
    }
    step_triple(&mut strict, &mut copy, &mut fresh, DT);
    assert_eq!(strict.focused_key().as_deref(), Some("close-8"));
    assert_eq!(element_by_key(&strict, "close-8").opacity, 1.0);
    assert_full_parity(&strict, &mut copy, &mut fresh, "focus-enter-scroll");
    #[cfg(debug_assertions)]
    assert!(
        strict.paint.keep.or_init().verify_shift[node_idx_by_key(&strict, "row-8")].is_none(),
        "focus-transitioning row must fail closed on scroll frame",
    );
}

#[test]
fn hidden_hover_owner_non_uniform_outer_group_rect_fails_closed() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).child(
            col()
                .key("outer-grp")
                .size(260.0, 80.0)
                .hover_group()
                .child(
                    col()
                        .key("vp")
                        .absolute(0.0, 0.0)
                        .size(260.0, 140.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            col()
                                .w_full()
                                .child(el().size(200.0, 70.0))
                                .child(
                                    row()
                                        .key("hidden-hover-btn")
                                        .size(120.0, 20.0)
                                        .fill(Color::srgb_u8(220, 96, 80))
                                        .hover_group_pointer()
                                        .group_opacity(0.0, 1.0)
                                        .on_press(|_: &mut ()| {})
                                        .child(
                                            el().key("hidden-glyph")
                                                .size(10.0, 10.0)
                                                .fill(Color::WHITE),
                                        ),
                                )
                                .child(
                                    el().key("plain")
                                        .size(120.0, 20.0)
                                        .fill(Color::srgb_u8(80, 175, 220)),
                                )
                                .child(el().size(200.0, 120.0)),
                        ),
                ),
        )
    }

    for scale in [1.0_f32, 2.0] {
        let (mut strict, mut copy, mut fresh) = new_triple((), view, (300.0, 200.0), scale);
        step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
        for step in 0..3 {
            for r in [&mut strict, &mut copy, &mut fresh] {
                scroll_notch(r, 130.0, 100.0, -5.0);
            }
            step_triple(&mut strict, &mut copy, &mut fresh, DT);
            let label = format!("non-uniform-group scale={scale} step={step}");
            assert_full_parity(&strict, &mut copy, &mut fresh, &label);
            #[cfg(debug_assertions)]
            {
                let sk = strict.paint.keep.or_init();
                assert!(
                    sk.verify_shift[node_idx_by_key(&strict, "hidden-hover-btn")].is_none(),
                    "{label}: stationary outer group_rect must refuse hidden hover_owner",
                );
                assert!(
                    sk.verify_shift[node_idx_by_key(&strict, "plain")].is_some(),
                    "{label}: plain sibling under stationary outer group_rect should still shift",
                );
            }
        }
    }

    // Positive control + rejection check for `cycle::scroll::record_scroll_slots`: the exact same
    // layout records a `ScrollSlot` when the outer container is unbounded (`DEFAULT_GROUP_RECT`),
    // and rejects it solely when `.hover_group()` introduces a bounded stationary outer `group_rect`.
    fn slot_view(bounded: &bool, _: &mut Cx<bool>) -> El {
        let mut outer = col().key("outer-grp").size(260.0, 90.0);
        if *bounded {
            outer = outer.hover_group();
        }
        col().size(300.0, 200.0).child(
            outer.child(
                col()
                    .key("vp")
                    .absolute(0.0, 0.0)
                    .size(260.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .w(260.0)
                            .h(500.0)
                            .child(
                                row()
                                    .key("hidden-hover-btn")
                                    .absolute(10.0, 80.0)
                                    .size(120.0, 20.0)
                                    .hover_group_pointer()
                                    .group_opacity(0.0, 1.0)
                                    .on_press(|_: &mut bool| {}),
                            )
                            .child(
                                el().key("vis-item")
                                    .absolute(10.0, 120.0)
                                    .size(120.0, 20.0)
                                    .fill(Color::srgb_u8(80, 175, 220)),
                            ),
                    ),
            ),
        )
    }
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let want_flags = SHIFT_VIS | INNER_HOVER | INNER_GROUP_HIDDEN;
    for (bounded, expected_slots) in [(false, 1usize), (true, 0usize)] {
        let mut rt = Runtime::new(bounded, slot_view, (300.0, 200.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to("vp", 0.0, 40.0));
        rt.frame(DT);
        let vp_idx = node_idx_by_key(&rt, "vp");
        let btn_idx = node_idx_by_key(&rt, "hidden-hover-btn");
        let vp_gr = rt.paint.inh_cold_of(&rt.paint.inh_scratch[vp_idx]).group_rect;
        let is_default_gr = vp_gr == crate::runtime::paint::inh::DEFAULT_GROUP_RECT;
        assert_eq!(is_default_gr, !bounded, "bounded={bounded}: unexpected vp group_rect {vp_gr:?}");
        assert_eq!(
            rt.paint.keep.or_init().shift[btn_idx].flags & want_flags,
            want_flags,
            "bounded={bounded}: hidden-hover-btn must keep SHIFT_VIS | INNER_HOVER | INNER_GROUP_HIDDEN",
        );
        assert_eq!(
            rt.paint.keep.or_init().cycles.scrolls.len(),
            expected_slots,
            "bounded={bounded}: expected {expected_slots} recorded ScrollSlot(s)",
        );
    }
}

#[derive(Clone)]
struct LayoutShiftState {
    pad: f32,
    closed: Vec<usize>,
}

fn push_layout_closed(st: &mut LayoutShiftState, idx: usize) {
    st.closed.push(idx);
}

fn layout_shift_view(s: &LayoutShiftState, _: &mut Cx<LayoutShiftState>) -> El {
    col().size(400.0, 120.0).child(
        row()
            .w_full()
            .h(40.0)
            .center_y()
            .child(el().key("pad").w(s.pad).h(40.0))
            .child(memo("card", (), || {
                build_sidebar_row(0, true, false, false, false, push_layout_closed).w(228.0)
            })),
    )
}

#[test]
fn layout_shift_reuses_resting_hidden_hover_owner_row_and_hits() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let (mut strict, mut copy, mut fresh) = new_triple(
            LayoutShiftState { pad: 20.0, closed: Vec::new() },
            layout_shift_view,
            (400.0, 120.0),
            scale,
        );
        step_triple(&mut strict, &mut copy, &mut fresh, 0.0);
        let before_rect = element_by_key(&copy, "close-0").rect;
        let before_shifted = copy.paint.keep.or_init().stats.shifted_hits;
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|st, tx| {
                tx.instant();
                st.pad = 52.0;
            });
        }
        step_triple(&mut strict, &mut copy, &mut fresh, DT);
        let label = format!("layout-shift scale={scale}");
        assert_full_parity(&strict, &mut copy, &mut fresh, &label);
        assert!(
            copy.paint.keep.or_init().stats.shifted_hits > before_shifted,
            "{label}: expected plan_layout_shift reuse on resting hidden hover_owner row",
        );

        let after_rect = element_by_key(&copy, "close-0").rect;
        assert!(
            (after_rect[0] - (before_rect[0] + 32.0)).abs() < 1e-3,
            "{label}: close-0 did not translate by +32 pt ({before_rect:?} -> {after_rect:?})",
        );
        let old_pt = rect_center(before_rect);
        let new_pt = rect_center(after_rect);
        let close0_id = copy.tree.node(node_idx_by_key(&copy, "close-0")).id;
        let close0_hit = copy
            .hit
            .hits
            .iter()
            .find(|&&(id, _)| id == close0_id)
            .map(|&(_, r)| r)
            .expect("layout-shifted resting close-0 must retain a hit entry");
        assert!(contains_pt(close0_hit, new_pt), "{label}: hit rect {close0_hit:?} missing {new_pt:?}");
        assert!(!contains_pt(close0_hit, old_pt), "{label}: hit rect {close0_hit:?} still covers {old_pt:?}");
        assert_eq!(element_by_key(&copy, "close-0").opacity, 0.0, "{label}: still hidden before move");

        let mut rt_old = Runtime::new(
            LayoutShiftState { pad: 20.0, closed: Vec::new() },
            layout_shift_view,
            (400.0, 120.0),
            Env::new(true, scale),
        );
        rt_old.set_paint_keep_copies(true);
        rt_old.frame(0.0);
        rt_old.update(|st, tx| {
            tx.instant();
            st.pad = 52.0;
        });
        rt_old.frame(DT);
        rt_old.pointer_move(old_pt.0, old_pt.1);
        rt_old.pointer_down(old_pt.0, old_pt.1);
        rt_old.pointer_up(old_pt.0, old_pt.1);
        rt_old.frame(DT);
        assert!(rt_old.state.closed.is_empty(), "{label}: stale pre-shift x must miss");

        copy.pointer_move(new_pt.0, new_pt.1);
        copy.pointer_down(new_pt.0, new_pt.1);
        copy.pointer_up(new_pt.0, new_pt.1);
        copy.frame(DT);
        assert_eq!(copy.state.closed, vec![0], "{label}: shifted close-0 must hit");
        assert_eq!(element_by_key(&copy, "close-0").opacity, 1.0, "{label}: close-0 revealed on hover");
    }
}
