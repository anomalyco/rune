//! Cross-platform pure-Rust unit tests for the Windows (`HWND`) native view planner:
//! physical-pixel clip/container rect math, `CreateRoundRectRgn` clamping, visibility/modal/inert
//! state transitions, Z-order reversal, `WS_EX_TRANSPARENT` toggling, and Tab key classification.

use crate::native_view::NativeViewTestExt;
use crate::native_view::focus::FocusDir;
use crate::{Cx, El, Env, NativeView, Runtime, el};

use super::plan::{
    PhysicalRect, RoundRegionSpec, SlotDiff, SlotTransition, WinAppliedState,
    child_resize_uses_async_pos, classify_tab_key, clip_and_inner_physical, inert_ex_style,
    plan_visibility_step, round_region_spec, shown_matches_win_draws, z_order_matches,
    z_order_steps,
};

#[test]
fn clip_and_inner_physical_unclipped_scrolled_and_2d_clipped() {
    // Unclipped: clip matches full physical rect, inner sits at (0, 0).
    let (clip, inner) = clip_and_inner_physical([20.0, 30.0, 200.0, 120.0], None);
    assert_eq!(clip, PhysicalRect::new(20, 30, 200, 120));
    assert_eq!(inner, PhysicalRect::new(0, 0, 200, 120));

    // Fractional edge-rounding keeps right/bottom edges aligned without 1px gaps.
    let (clip, inner) = clip_and_inner_physical([10.4, 20.6, 99.6, 50.4], None);
    assert_eq!(clip, PhysicalRect::new(10, 21, 100, 50));
    assert_eq!(inner, PhysicalRect::new(0, 0, 100, 50));

    // Top-clipped by 25px scroll: outer shrinks to visible 95px, inner shifts up -25px keeping
    // full 120px height so child HWNDs are clipped instead of resized.
    let (clip, inner) =
        clip_and_inner_physical([10.0, -25.0, 200.0, 120.0], Some([10.0, 0.0, 200.0, 95.0]));
    assert_eq!(clip, PhysicalRect::new(10, 0, 200, 95));
    assert_eq!(inner, PhysicalRect::new(0, -25, 200, 120));

    // 2D clipped (left by 15px, top by 10px, bottom by 20px).
    let (clip, inner) =
        clip_and_inner_physical([5.0, 10.0, 100.0, 80.0], Some([20.0, 20.0, 85.0, 50.0]));
    assert_eq!(clip, PhysicalRect::new(20, 20, 85, 50));
    assert_eq!(inner, PhysicalRect::new(-15, -10, 100, 80));
}

#[test]
fn clip_and_inner_physical_sanitizes_non_finite_and_extreme_values() {
    let (clip, inner) =
        clip_and_inner_physical([f32::NAN, f32::INFINITY, -10.0, f32::NEG_INFINITY], None);
    assert_eq!(clip, PhysicalRect::new(0, 0, 0, 0));
    assert!(clip.is_empty());
    assert!(inner.is_empty());

    let (clip, inner) = clip_and_inner_physical(
        [1e12, -1e12, 1e12, 500.0],
        Some([50.0, 50.0, 100.0, 100.0]),
    );
    assert_eq!(clip, PhysicalRect::new(50, 50, 100, 100));
    assert_eq!(inner.h, 500);
    assert!(!clip.is_empty());
}

#[test]
fn round_region_spec_clamping_and_boundaries() {
    // Zero, negative, non-finite, or degenerate dimensions produce no region.
    assert_eq!(round_region_spec(100, 60, 0.0), None);
    assert_eq!(round_region_spec(100, 60, -8.0), None);
    assert_eq!(round_region_spec(100, 60, f32::NAN), None);
    assert_eq!(round_region_spec(100, 60, f32::INFINITY), None);
    assert_eq!(round_region_spec(0, 60, 12.0), None);
    assert_eq!(round_region_spec(100, -1, 12.0), None);
    // Tiny radius rounding to 0px ellipse avoids a degenerate GDI region.
    assert_eq!(round_region_spec(100, 60, 0.1), None);

    // Normal radius: diameter = 2 * r, right/bottom = dim + 1 (GDI exclusive right/bottom).
    assert_eq!(
        round_region_spec(320, 200, 12.0),
        Some(RoundRegionSpec { right: 321, bottom: 201, ellipse: 24 })
    );

    // Oversized radius clamps to half the shorter side (full pill / circle).
    assert_eq!(
        round_region_spec(200, 40, 999.0),
        Some(RoundRegionSpec { right: 201, bottom: 41, ellipse: 40 })
    );
    assert_eq!(
        round_region_spec(41, 200, 50.0),
        Some(RoundRegionSpec { right: 42, bottom: 201, ellipse: 41 })
    );

    // Extreme integer dimensions saturate safely without overflow.
    assert_eq!(
        round_region_spec(i32::MAX, 100, 20.0),
        Some(RoundRegionSpec { right: i32::MAX, bottom: 101, ellipse: 40 })
    );
}

#[test]
fn visibility_modal_unmount_and_inert_state_transitions() {
    struct State {
        bg: NativeView,
        modal_slot: NativeView,
        mounted: bool,
        inert: bool,
        modal_open: bool,
        radius: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().size(200.0, 120.0);
        if s.mounted {
            let mut host = el()
                .key("bg")
                .absolute(10.0, 10.0)
                .size(100.0, 60.0)
                .radius(s.radius)
                .native_view(&s.bg);
            if s.inert {
                host = el().inert().child(host);
            }
            root = root.child(host);
        }
        if s.modal_open {
            root = root.child(
                el().key("modal")
                    .modal(true, |_: &mut State| {})
                    .size(200.0, 120.0)
                    .child(el().key("inside").size(80.0, 40.0).native_view(&s.modal_slot)),
            );
        }
        root
    }

    let bg = NativeView::new();
    let modal_slot = NativeView::new();
    let mut rt = Runtime::new(
        State {
            bg: bg.clone(),
            modal_slot: modal_slot.clone(),
            mounted: true,
            inert: false,
            modal_open: false,
            radius: 0.0,
        },
        view,
        (200.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    // 1. Initial mount at 2x scale -> Show with physical pixels (20, 20, 200, 120), hit_enabled.
    let (shown, tx) = plan_visibility_step(&[], rt.native_views());
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].view_id, bg.id());
    assert_eq!(shown[0].clip_rect, PhysicalRect::new(20, 20, 200, 120));
    assert_eq!(shown[0].inner_rect, PhysicalRect::new(0, 0, 200, 120));
    assert_eq!(shown[0].region, None);
    assert!(shown[0].hit_enabled);
    assert_eq!(tx, vec![SlotTransition::Show(shown[0].clone())]);
    assert!(shown_matches_win_draws(&shown, rt.native_views()));

    // 2. Toggle `El::inert` + corner radius -> Update with `went_inert = true` & `region_changed`.
    rt.state.inert = true;
    rt.state.radius = 8.0; // 16px at 2x scale
    rt.invalidate();
    rt.frame(0.016);
    assert!(!shown_matches_win_draws(&shown, rt.native_views()));
    let (shown2, tx2) = plan_visibility_step(&shown, rt.native_views());
    assert_eq!(shown2.len(), 1);
    assert!(!shown2[0].hit_enabled);
    assert_eq!(
        shown2[0].region,
        Some(RoundRegionSpec { right: 201, bottom: 121, ellipse: 32 })
    );
    assert_eq!(
        tx2,
        vec![SlotTransition::Update {
            prev: shown[0].clone(),
            next: shown2[0].clone(),
            diff: SlotDiff {
                newly_shown: false,
                clip_changed: false,
                inner_changed: false,
                region_changed: true,
                clip_region_changed: false,
                hit_changed: true,
                went_inert: true,
            },
        }]
    );

    // 3. Clear `El::inert` -> hit_changed without went_inert.
    rt.state.inert = false;
    rt.invalidate();
    rt.frame(0.032);
    let (shown3, tx3) = plan_visibility_step(&shown2, rt.native_views());
    assert!(shown3[0].hit_enabled);
    assert_eq!(tx3.len(), 1);
    assert!(matches!(
        tx3[0],
        SlotTransition::Update {
            diff: SlotDiff { hit_changed: true, went_inert: false, .. },
            ..
        }
    ));

    // 4. Open `El::modal` -> background slot hides, modal slot shows.
    rt.state.modal_open = true;
    rt.invalidate();
    rt.frame(0.048);
    let (shown4, tx4) = plan_visibility_step(&shown3, rt.native_views());
    assert_eq!(shown4.len(), 1);
    assert_eq!(shown4[0].view_id, modal_slot.id());
    assert_eq!(tx4, vec![SlotTransition::Show(shown4[0].clone()), SlotTransition::Hide(bg.id())]);

    // 5. Close `El::modal` -> modal slot hides, background slot re-shows.
    rt.state.modal_open = false;
    rt.invalidate();
    rt.frame(0.064);
    let (shown5, tx5) = plan_visibility_step(&shown4, rt.native_views());
    assert_eq!(shown5.len(), 1);
    assert_eq!(shown5[0].view_id, bg.id());
    assert_eq!(tx5, vec![SlotTransition::Show(shown5[0].clone()), SlotTransition::Hide(modal_slot.id())]);

    // 6. Unmount -> background slot hides cleanly.
    rt.state.mounted = false;
    rt.invalidate();
    rt.frame(0.080);
    let (shown6, tx6) = plan_visibility_step(&shown5, rt.native_views());
    assert!(shown6.is_empty());
    assert_eq!(tx6, vec![SlotTransition::Hide(bg.id())]);
    assert!(shown_matches_win_draws(&shown6, rt.native_views()));
}

#[test]
fn duplicate_slot_and_zero_size_draw_culling() {
    let slot = NativeView::new();
    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| {
            el().size(200.0, 100.0)
                .child(el().key("first").absolute(0.0, 0.0).size(40.0, 40.0).native_view(s))
                .child(el().key("second").absolute(50.0, 10.0).size(80.0, 50.0).native_view(s))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 2);

    // Last draw wins when the same slot appears twice in one frame.
    let (shown, _) = plan_visibility_step(&[], rt.native_views());
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].clip_rect, PhysicalRect::new(50, 10, 80, 50));
    assert!(shown_matches_win_draws(&shown, rt.native_views()));

    // A sub-half-pixel width collapsing to 0 physical pixels culls cleanly to `None`.
    let mut tiny = rt.native_views()[1].clone();
    tiny.rect = [10.0, 10.0, 0.2, 50.0];
    assert_eq!(WinAppliedState::from_draw(&tiny), None);
    let (culled, tx) = plan_visibility_step(&shown, &[tiny]);
    assert!(culled.is_empty());
    assert_eq!(tx, vec![SlotTransition::Hide(slot.id())]);
}

#[test]
fn z_order_matching_and_top_to_bottom_steps() {
    // Painter's order: 1 (back), 2 (mid), 3 (front) -> Win32 top-to-bottom: 3, 2, 1.
    let painter = [101usize, 202, 303];
    assert!(z_order_matches(&[303, 202, 101], &painter));
    // Interleaved unrelated sibling HWNDs are tolerated.
    assert!(z_order_matches(&[999, 303, 888, 202, 777, 101, 666], &painter));
    // Wrong order fails.
    assert!(!z_order_matches(&[101, 202, 303], &painter));
    assert!(!z_order_matches(&[303, 101, 202], &painter));
    assert!(!z_order_matches(&[303, 202], &painter));

    assert_eq!(
        z_order_steps(&painter),
        vec![(303, None), (202, Some(303)), (101, Some(202))]
    );
    assert_eq!(z_order_steps(&[]), Vec::new());
}

#[test]
fn inert_ex_style_and_tab_key_classification() {
    const TRANSPARENT: u32 = 0x20;
    const BASE: u32 = 0x04;

    // Enabling when already non-transparent is a no-op.
    assert_eq!(inert_ex_style(BASE, true, TRANSPARENT), None);
    // Disabling sets WS_EX_TRANSPARENT.
    assert_eq!(inert_ex_style(BASE, false, TRANSPARENT), Some(BASE | TRANSPARENT));
    // Already transparent when disabled is a no-op.
    assert_eq!(inert_ex_style(BASE | TRANSPARENT, false, TRANSPARENT), None);
    // Re-enabling clears WS_EX_TRANSPARENT.
    assert_eq!(inert_ex_style(BASE | TRANSPARENT, true, TRANSPARENT), Some(BASE));

    const VK_TAB: u16 = 0x09;
    assert_eq!(classify_tab_key(VK_TAB, false, false, false, VK_TAB), Some(FocusDir::Forward));
    assert_eq!(classify_tab_key(VK_TAB, true, false, false, VK_TAB), Some(FocusDir::Backward));
    assert_eq!(classify_tab_key(VK_TAB, false, true, false, VK_TAB), None);
    assert_eq!(classify_tab_key(VK_TAB, false, false, true, VK_TAB), None);
    assert_eq!(classify_tab_key(0x0D, false, false, false, VK_TAB), None);
}

#[test]
fn hwnd_plan_excludes_under_draws_and_dcomp_plan_handles_clip_radius_opacity_and_z_order() {
    use super::plan::{DcompUnderState, dcomp_needs_opacity_effect, dcomp_under_plan_from_draws};
    use crate::NativeViewPlacement;

    let under_a = NativeView::new();
    let under_b = NativeView::new();
    let above_c = NativeView::new();

    let mut rt = Runtime::new(
        (under_a.clone(), under_b.clone(), above_c.clone()),
        |(a, b, c), _| {
            el().size(300.0, 200.0)
                .child(
                    el().key("a1")
                        .absolute(10.0, 20.0)
                        .size(100.0, 60.0)
                        .radius(8.0)
                        .native_view_with_placement(a, NativeViewPlacement::Under),
                )
                .child(
                    el().key("b")
                        .absolute(50.0, 40.0)
                        .size(80.0, 40.0)
                        .radius(99.0)
                        .opacity(0.6)
                        .native_view_with_placement(b, NativeViewPlacement::Under),
                )
                .child(
                    el().key("c")
                        .absolute(160.0, 10.0)
                        .size(90.0, 50.0)
                        .native_view_with_placement(c, NativeViewPlacement::Above),
                )
                .child(
                    // Duplicate `a` later in painter's order wins and moves in front of `b`.
                    el().key("a2")
                        .absolute(12.0, 24.0)
                        .size(120.0, 80.0)
                        .radius(10.0)
                        .native_view_with_placement(a, NativeViewPlacement::Under),
                )
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // HWND planner keeps only `Above` draws.
    let (hwnd_shown, _) = plan_visibility_step(&[], rt.native_views());
    assert_eq!(hwnd_shown.len(), 1);
    assert_eq!(hwnd_shown[0].view_id, above_c.id());
    assert!(shown_matches_win_draws(&hwnd_shown, rt.native_views()));

    // DirectComposition planner keeps only `Under` winners in back-to-front Z-order (`b` then `a`).
    let mut draws = rt.native_views().to_vec();
    draws[3].clip = Some([22.0, 30.0, 100.0, 60.0]);
    let plan = dcomp_under_plan_from_draws(&draws);
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0].view_id, under_b.id());
    assert_eq!(plan[0].radius, 20.0, "radius must clamp to half the shorter side");
    assert!(dcomp_needs_opacity_effect(plan[0].opacity));
    assert_eq!(plan[1].view_id, under_a.id());
    assert_eq!(plan[1].clip_origin, [22.0, 30.0]);
    assert_eq!(plan[1].clip_size, [100.0, 60.0]);
    assert_eq!(plan[1].inner_offset, [-10.0, -6.0]);
    assert_eq!(plan[1].inner_size, [120.0, 80.0]);
    assert!(!dcomp_needs_opacity_effect(plan[1].opacity));

    // Non-finite coords, zero-area, or dimmed opacity cull cleanly.
    let mut bad_nan = draws[3].clone();
    bad_nan.rect[0] = f32::NAN;
    assert_eq!(DcompUnderState::from_draw(&bad_nan), None);
    let mut bad_dim = draws[3].clone();
    bad_dim.opacity = 0.001;
    assert_eq!(DcompUnderState::from_draw(&bad_dim), None);
    assert!(!dcomp_needs_opacity_effect(0.999));
    assert!(dcomp_needs_opacity_effect(0.998));
}

#[test]
fn child_resize_uses_async_pos_distinguishes_invalid_same_process_and_foreign_children() {
    // Missing thread or process ID (`GetWindowThreadProcessId` failure / destroyed HWND) -> bail.
    assert_eq!(child_resize_uses_async_pos(1000, 0, 1000), None);
    assert_eq!(child_resize_uses_async_pos(1000, 0, 2000), None);
    assert_eq!(child_resize_uses_async_pos(1000, 42, 0), None);
    assert_eq!(child_resize_uses_async_pos(1000, 0, 0), None);

    // Same-process child (including another thread in this process) stays synchronous.
    assert_eq!(child_resize_uses_async_pos(1000, 42, 1000), Some(false));
    assert_eq!(child_resize_uses_async_pos(1000, 99, 1000), Some(false));

    // Cross-process child uses `SWP_ASYNCWINDOWPOS` so a stalled foreign loop cannot block us.
    assert_eq!(child_resize_uses_async_pos(1000, 42, 2000), Some(true));
    assert_eq!(child_resize_uses_async_pos(1000, 99, 1), Some(true));
}

#[test]
fn win_rounded_ancestor_clip_translates_diffs_and_clears() {
    use super::plan::{WinClipRegion, WinRoundedClip, win_rounded_clip_from_draw};
    use crate::{NativeViewDraw, NativeViewPlacement, NativeViewRoundedClip};

    let clip = PhysicalRect::new(20, 100, 240, 120);
    let card = NativeViewRoundedClip { rect: [20.0, 20.0, 240.0, 200.0], radii: [8.0, 12.0, 16.0, 6.0] };
    let local = win_rounded_clip_from_draw(clip, Some(card)).expect("touches bottom corners");
    assert_eq!(local, WinRoundedClip { left: 0, top: -80, right: 240, bottom: 120, ellipses: [16, 24, 32, 12] });

    // Zero radii or inset clip clear of all corner zones stay None.
    assert_eq!(win_rounded_clip_from_draw(clip, None), None);
    assert_eq!(
        win_rounded_clip_from_draw(clip, Some(NativeViewRoundedClip { rect: card.rect, radii: [0.0; 4] })),
        None
    );
    assert_eq!(win_rounded_clip_from_draw(PhysicalRect::new(50, 50, 100, 100), Some(card)), None);

    // WinAppliedState tracks clip_region and SlotDiff flags transition back to None when cleared.
    let slot = NativeView::new();
    let base = NativeViewDraw::from_parts(
        rune_motion::NodeId(1),
        slot.id(),
        [20.0, 100.0, 240.0, 120.0],
        None,
        0.0,
        false,
        1.0,
        NativeViewPlacement::Above,
        false,
        true,
        Vec::new(),
        slot.downgrade(),
        None,
    );
    let rounded_state = WinAppliedState::from_draw(&base.clone().with_rounded_clip(Some(card))).unwrap();
    assert_eq!(
        rounded_state.clip_region,
        Some(WinClipRegion { width: 240, height: 120, rounded: Some(local), cutouts: Vec::new() })
    );
    assert!(!SlotDiff::compute(Some(&rounded_state), &rounded_state).clip_region_changed);
    let cleared_state = WinAppliedState::from_draw(&base).unwrap();
    assert_eq!(cleared_state.clip_region, None);
    assert!(SlotDiff::compute(Some(&rounded_state), &cleared_state).clip_region_changed);
}

#[test]
fn dcomp_under_state_translates_normalizes_and_clears_rounded_ancestor_clip() {
    use super::plan::{DcompRoundedClip, DcompUnderState};
    use crate::{NativeViewDraw, NativeViewPlacement, NativeViewRoundedClip};

    let slot = NativeView::new();
    let card = NativeViewRoundedClip { rect: [20.0, 20.0, 240.0, 200.0], radii: [8.0, 12.0, 16.0, 6.0] };
    let base = NativeViewDraw::from_parts(
        rune_motion::NodeId(2),
        slot.id(),
        [20.0, 100.0, 240.0, 120.0],
        None,
        4.0,
        false,
        1.0,
        NativeViewPlacement::Under,
        false,
        true,
        Vec::new(),
        slot.downgrade(),
        None,
    );
    let rounded = DcompUnderState::from_draw(&base.clone().with_rounded_clip(Some(card))).unwrap();
    assert_eq!(
        rounded.rounded_clip,
        Some(DcompRoundedClip {
            left: 0.0,
            top: -80.0,
            right: 240.0,
            bottom: 120.0,
            radii: [8.0, 12.0, 16.0, 6.0],
        })
    );

    // Explicit rectangular scroll clip shifts rounded_clip into clip_visual-local pixels.
    let mut scrolled = base.clone().with_rounded_clip(Some(card));
    scrolled.clip = Some([20.0, 120.0, 240.0, 100.0]);
    let scrolled_state = DcompUnderState::from_draw(&scrolled).unwrap();
    assert_eq!(scrolled_state.rounded_clip.unwrap().top, -100.0);
    assert_ne!(scrolled_state, rounded);

    // Oversized radii normalize to fit the shorter edge.
    let mut pill = base.clone();
    pill.rect = [0.0, 0.0, 200.0, 100.0];
    pill.rounded_clip = Some(NativeViewRoundedClip { rect: [0.0, 0.0, 200.0, 100.0], radii: [999.0; 4] });
    assert_eq!(DcompUnderState::from_draw(&pill).unwrap().rounded_clip.unwrap().radii, [50.0; 4]);

    // Inset view clear of all corners, zero radii, NaN rect, or None stay None.
    let mut inset = base.clone().with_rounded_clip(Some(card));
    inset.rect = [50.0, 50.0, 100.0, 100.0];
    assert_eq!(DcompUnderState::from_draw(&inset).unwrap().rounded_clip, None);
    let zero = NativeViewRoundedClip { rect: card.rect, radii: [0.0; 4] };
    assert_eq!(DcompUnderState::from_draw(&base.clone().with_rounded_clip(Some(zero))).unwrap().rounded_clip, None);
    let nan = NativeViewRoundedClip { rect: [f32::NAN, 0.0, 100.0, 100.0], radii: [12.0; 4] };
    assert_eq!(DcompUnderState::from_draw(&base.clone().with_rounded_clip(Some(nan))).unwrap().rounded_clip, None);
    let cleared = DcompUnderState::from_draw(&base).unwrap();
    assert_eq!(cleared.rounded_clip, None);
    assert_ne!(cleared, rounded);
}
