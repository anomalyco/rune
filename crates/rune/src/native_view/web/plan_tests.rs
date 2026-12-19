//! Pure-Rust deterministic unit tests for web (`wasm32`) `El::native_view` frame planning,
//! CSS `clip-path` occlusion masks, document-mode vertical offsets, z-index stacking, and the
//! Rust <-> `bridge.js` JSON focus/sync contract.

use rune_json::json;

use crate::{Color, Cx, El, Env, NativeView, NativeViewDraw, Occluder, Runtime, ScrollSpec, col, el};

use super::super::cutout::{ClipCutout, MaskPlan};
use super::super::focus::{FocusDir, PlatformFocusEvent, ResponderCommand};
use super::super::NativeViewId;
use super::plan::{
    SLOT_FLAG_CLIP_PATH_CHANGED, SLOT_FLAG_HAS_CLIP_PATH, SLOT_FLAG_HIDE, SLOT_FLAG_INERT,
    SLOT_FLAG_OCCLUDED, SLOT_UPDATE_STRIDE, WebFocusSignal, WebSlotPlan, build_frame_plan,
    css_clip_path, encode_slot_updates, parse_focus_event, responder_command_json,
};

fn make_draw(
    view: &NativeView,
    rect: [f32; 4],
    clip: Option<[f32; 4]>,
    radius: f32,
    opacity: f32,
    inert: bool,
    occluders: Vec<Occluder>,
) -> NativeViewDraw {
    NativeViewDraw::from_parts(
        rune_motion::NodeId(1),
        view.id(),
        rect,
        clip,
        radius,
        false,
        opacity,
        crate::NativeViewPlacement::Above,
        inert,
        true,
        occluders,
        view.downgrade(),
        None,
    )
}

#[test]
fn physical_to_css_conversion_scroll_clip_and_radius_clamping() {
    let slot = NativeView::new();
    // 2x DPR: full rect [20, -50, 400, 240]px -> [10, -25, 200, 120] CSS px.
    // Visible clip [20, 0, 400, 190]px -> [10, 0, 200, 95] CSS px.
    // Radius 24px -> 12 CSS px.
    let draw = make_draw(
        &slot,
        [20.0, -50.0, 400.0, 240.0],
        Some([20.0, 0.0, 400.0, 190.0]),
        24.0,
        0.85,
        true,
        Vec::new(),
    );

    let plan = WebSlotPlan::from_draw(&draw, 2.0, 0.0, 1).expect("valid visible draw");
    assert_eq!(plan.view_id, slot.id());
    assert_eq!(plan.clip_frame, [10.0, 0.0, 200.0, 95.0]);
    assert_eq!(plan.inner_frame, [0.0, -25.0, 200.0, 120.0]);
    assert_eq!(plan.radius, 12.0);
    assert_eq!(plan.opacity, 0.85);
    assert!(plan.inert);
    assert!(!plan.fully_occluded);
    assert_eq!(plan.clip_path, None);
    assert_eq!(plan.z_index, 1);

    // Oversized radius clamps to half of the shorter inner side.
    let huge_r = make_draw(&slot, [0.0, 0.0, 80.0, 40.0], None, 200.0, 1.0, false, Vec::new());
    let clamped = WebSlotPlan::from_draw(&huge_r, 1.0, 0.0, 1).expect("clamped radius");
    assert_eq!(clamped.radius, 20.0);

    // Zero or non-finite rect is rejected cleanly.
    let zero = make_draw(&slot, [0.0, 0.0, 0.0, 40.0], None, 0.0, 1.0, false, Vec::new());
    assert!(WebSlotPlan::from_draw(&zero, 1.0, 0.0, 1).is_none());
    let nan = make_draw(&slot, [f32::NAN, 0.0, 40.0, 40.0], None, 0.0, 1.0, false, Vec::new());
    assert!(WebSlotPlan::from_draw(&nan, 1.0, 0.0, 1).is_none());
}

#[test]
fn document_mode_offset_shifts_clip_frame_without_shifting_local_cutouts() {
    let slot = NativeView::new();
    // Band-relative coordinates at 2x scale: host at [40, 100, 200, 120]px -> [20, 50, 100, 60] CSS.
    // Non-modal popover occluder at [60, 120, 80, 40]px -> [30, 60, 40, 20] CSS, which is
    // [10, 10, 40, 20] in clip-local coordinates regardless of document scroll offset.
    let occ = Occluder::from_parts(
        [60.0, 120.0, 80.0, 40.0],
        [0.0; 4],
        1.0,
        Some(Color::WHITE),
    );
    let draw = make_draw(&slot, [40.0, 100.0, 200.0, 120.0], None, 0.0, 1.0, false, vec![occ]);

    let plan = WebSlotPlan::from_draw(&draw, 2.0, 640.0, 1).expect("document draw");
    assert_eq!(plan.clip_frame, [20.0, 690.0, 100.0, 60.0]);
    assert_eq!(plan.inner_frame, [0.0, 0.0, 100.0, 60.0]);
    assert_eq!(
        plan.clip_path.as_deref(),
        Some("path(evenodd, 'M0 0H100V60H0Z M10 10H50V30H10Z')")
    );
}

#[test]
fn css_clip_path_covers_none_square_rounded_overlapping_and_fully_occluded() {
    // 1. None -> no clip-path.
    assert_eq!(css_clip_path(100.0, 80.0, &[], &MaskPlan::None), None);

    // 2. Fully occluded -> inset(50%).
    assert_eq!(
        css_clip_path(100.0, 80.0, &[], &MaskPlan::FullyOccluded).as_deref(),
        Some("inset(50%)")
    );

    // 3. Disjoint rounded-corner cutout -> evenodd SVG path with elliptical arcs.
    let rounded = vec![ClipCutout {
        rect: [10.0, 20.0, 60.0, 40.0],
        radii: [8.0, 8.0, 8.0, 8.0],
    }];
    let path = css_clip_path(100.0, 80.0, &rounded, &MaskPlan::EvenOddCutouts)
        .expect("evenodd path");
    assert!(path.starts_with("path(evenodd, 'M0 0H100V80H0Z "));
    assert!(path.contains("M18 20H62A8 8 0 0 1 70 28V52A8 8 0 0 1 62 60H18A8 8 0 0 1 10 52V28A8 8 0 0 1 18 20Z"));

    // 4. Overlapping cutouts -> nonzero disjoint visible rectangles (never parity-inverting).
    let slot = NativeView::new();
    let occ_a = Occluder::from_parts(
        [20.0, 20.0, 50.0, 50.0],
        [0.0; 4],
        1.0,
        Some(Color::WHITE),
    );
    let occ_b = Occluder::from_parts(
        [40.0, 30.0, 50.0, 50.0],
        [0.0; 4],
        1.0,
        Some(Color::WHITE),
    );
    let draw = make_draw(
        &slot,
        [0.0, 0.0, 100.0, 100.0],
        None,
        0.0,
        1.0,
        false,
        vec![occ_a, occ_b],
    );
    let plan = WebSlotPlan::from_draw(&draw, 1.0, 0.0, 1).expect("overlapping occluders");
    let cp = plan.clip_path.as_deref().expect("nonzero clip-path");
    assert!(cp.starts_with("path(nonzero, '"), "overlapping holes must use nonzero fill rule: {cp}");
    assert!(!plan.fully_occluded);

    // 5. Full cover -> fully_occluded + inset(50%).
    let full = Occluder::from_parts(
        [0.0, 0.0, 100.0, 100.0],
        [0.0; 4],
        1.0,
        Some(Color::WHITE),
    );
    let covered = make_draw(&slot, [0.0, 0.0, 100.0, 100.0], None, 0.0, 1.0, false, vec![full]);
    let covered_plan = WebSlotPlan::from_draw(&covered, 1.0, 0.0, 1).expect("covered");
    assert!(covered_plan.fully_occluded);
    assert_eq!(covered_plan.clip_path.as_deref(), Some("inset(50%)"));
}

#[test]
fn build_frame_plan_deduplicates_last_winner_and_assigns_stacking_order_and_json() {
    let a = NativeView::new();
    let b = NativeView::new();
    let draws = vec![
        make_draw(&a, [0.0, 0.0, 50.0, 50.0], None, 0.0, 1.0, false, Vec::new()),
        make_draw(&b, [10.0, 10.0, 60.0, 40.0], None, 6.0, 0.5, true, Vec::new()),
        make_draw(&a, [30.0, 20.0, 80.0, 40.0], None, 0.0, 1.0, false, Vec::new()),
    ];

    let plans = build_frame_plan(&draws, 1.0, 0.0);
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[0].view_id, b.id());
    assert_eq!(plans[0].z_index, 1);
    assert_eq!(plans[1].view_id, a.id());
    assert_eq!(plans[1].clip_frame, [30.0, 20.0, 80.0, 40.0]);
    assert_eq!(plans[1].z_index, 2);

    let decode_id = |rec: &[f64]| (rec[0] as u32 as u64) | ((rec[1] as u32 as u64) << 32);

    // Initial emit: both slots emitted with CLIP_PATH_CHANGED and exact numeric lanes.
    let mut nums = Vec::new();
    let mut clips = String::new();
    encode_slot_updates(&[], &plans, &[], false, &mut nums, &mut clips);
    assert_eq!(nums.len(), 2 * SLOT_UPDATE_STRIDE);
    assert!(clips.is_empty());
    let r0 = &nums[0..SLOT_UPDATE_STRIDE];
    let r1 = &nums[SLOT_UPDATE_STRIDE..2 * SLOT_UPDATE_STRIDE];
    assert_eq!(decode_id(r0), b.id().get());
    assert_eq!(&r0[2..6], &[10.0, 10.0, 60.0, 40.0]);
    assert_eq!(&r0[6..10], &[0.0, 0.0, 60.0, 40.0]);
    assert_eq!(r0[10], 6.0);
    assert_eq!(r0[11], 0.5);
    assert_eq!(r0[12] as u32, SLOT_FLAG_INERT | SLOT_FLAG_CLIP_PATH_CHANGED);
    assert_eq!(r0[13], 1.0);
    assert_eq!(decode_id(r1), a.id().get());
    assert_eq!(r1[10], 0.0);
    assert_eq!(r1[11], 1.0);
    assert_eq!(r1[12] as u32, SLOT_FLAG_CLIP_PATH_CHANGED);
    assert_eq!(r1[13], 2.0);

    // Identical frame emits nothing (and reuses cleared buffers).
    encode_slot_updates(&plans, &plans, &[], false, &mut nums, &mut clips);
    assert!(nums.is_empty() && clips.is_empty());

    // Moving only `a` emits only `a` with no CLIP_PATH_CHANGED flag; `b` is skipped.
    let mut moved = plans.clone();
    moved[1].clip_frame[0] = 44.0;
    encode_slot_updates(&plans, &moved, &[], false, &mut nums, &mut clips);
    assert_eq!(nums.len(), SLOT_UPDATE_STRIDE);
    assert_eq!(decode_id(&nums), a.id().get());
    assert_eq!(nums[2], 44.0);
    assert_eq!(nums[12] as u32, 0);
    assert!(clips.is_empty());

    // `newly_attached` and `force_all` (e.g. scale change) re-emit unchanged slots with CLIP_PATH_CHANGED.
    encode_slot_updates(&moved, &moved, &[b.id()], false, &mut nums, &mut clips);
    assert_eq!(nums.len(), SLOT_UPDATE_STRIDE);
    assert_eq!(decode_id(&nums), b.id().get());
    assert_eq!(nums[12] as u32, SLOT_FLAG_INERT | SLOT_FLAG_CLIP_PATH_CHANGED);

    encode_slot_updates(&moved, &moved, &[], true, &mut nums, &mut clips);
    assert_eq!(nums.len(), 2 * SLOT_UPDATE_STRIDE);
    assert_eq!(nums[12] as u32 & SLOT_FLAG_CLIP_PATH_CHANGED, SLOT_FLAG_CLIP_PATH_CHANGED);
    assert_eq!(nums[SLOT_UPDATE_STRIDE + 12] as u32 & SLOT_FLAG_CLIP_PATH_CHANGED, SLOT_FLAG_CLIP_PATH_CHANGED);

    // Clip-path set (NUL-delimited across 2 slots), unchanged on move, toggled on occlusion, and cleared.
    let mut with_cp = moved.clone();
    with_cp[0].clip_path = Some("path(evenodd, 'M0 0H1V1H0Z')".into());
    with_cp[1].clip_path = Some("inset(50%)".into());
    with_cp[1].fully_occluded = true;
    encode_slot_updates(&moved, &with_cp, &[], false, &mut nums, &mut clips);
    assert_eq!(clips, "path(evenodd, 'M0 0H1V1H0Z')\0inset(50%)");
    assert_eq!(nums[12] as u32, SLOT_FLAG_INERT | SLOT_FLAG_HAS_CLIP_PATH | SLOT_FLAG_CLIP_PATH_CHANGED);
    assert_eq!(nums[SLOT_UPDATE_STRIDE + 12] as u32, SLOT_FLAG_OCCLUDED | SLOT_FLAG_HAS_CLIP_PATH | SLOT_FLAG_CLIP_PATH_CHANGED);

    let mut cp_moved = with_cp.clone();
    cp_moved[0].clip_frame[1] = 18.0;
    encode_slot_updates(&with_cp, &cp_moved, &[], false, &mut nums, &mut clips);
    assert_eq!(nums.len(), SLOT_UPDATE_STRIDE);
    assert_eq!(nums[12] as u32, SLOT_FLAG_INERT | SLOT_FLAG_HAS_CLIP_PATH);
    assert!(clips.is_empty(), "unchanged clip-path must not re-send string");

    let mut cleared = cp_moved.clone();
    cleared[0].clip_path = None;
    cleared[1].fully_occluded = false;
    cleared[1].clip_path = Some("path(evenodd, 'M0 0H2V2H0Z')".into());
    encode_slot_updates(&cp_moved, &cleared, &[], false, &mut nums, &mut clips);
    assert_eq!(nums[12] as u32, SLOT_FLAG_INERT | SLOT_FLAG_CLIP_PATH_CHANGED);
    assert_eq!(nums[SLOT_UPDATE_STRIDE + 12] as u32, SLOT_FLAG_HAS_CLIP_PATH | SLOT_FLAG_CLIP_PATH_CHANGED);
    assert_eq!(clips, "path(evenodd, 'M0 0H2V2H0Z')", "cleared slot must not consume a NUL segment");

    // Removing `a` emits HIDE for `a` only; empty-to-empty emits nothing.
    encode_slot_updates(&cleared, &cleared[..1], &[], false, &mut nums, &mut clips);
    assert_eq!(nums.len(), SLOT_UPDATE_STRIDE);
    assert_eq!(decode_id(&nums), a.id().get());
    assert_eq!(nums[12] as u32, SLOT_FLAG_HIDE);
    assert!(clips.is_empty());

    encode_slot_updates(&[], &[], &[], false, &mut nums, &mut clips);
    assert!(nums.is_empty() && clips.is_empty());

    // 64-bit IDs above IEEE 754 f64 safe-integer precision (2^53 - 1) round-trip cleanly.
    let big_id = NativeViewId::from_raw((1u64 << 53) + 0x1234_5679).expect("non-zero");
    let mut big = cleared[0].clone();
    big.view_id = big_id;
    encode_slot_updates(&[], &[big], &[], false, &mut nums, &mut clips);
    assert_eq!(decode_id(&nums), big_id.get());
}

#[test]
fn runtime_scroll_and_non_modal_overlay_produce_web_slot_plan_with_clip_and_cutout() {
    struct State {
        slot: NativeView,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(240.0, 160.0)
            .child(
                col().size(200.0, 100.0).scroll(ScrollSpec::default()).child(
                    col().w_full()
                        .child(el().size(200.0, 40.0))
                        .child(el().key("host").size(160.0, 100.0).radius(10.0).native_view(&s.slot)),
                ),
            )
            .child(
                el().key("popover")
                    .absolute(80.0, 20.0)
                    .size(60.0, 40.0)
                    .radius(8.0)
                    .fill(Color { r: 0.18, g: 0.19, b: 0.22, a: 1.0 }),
            )
    }

    let slot = NativeView::new();
    let mut rt = Runtime::new(
        State { slot: slot.clone() },
        view,
        (240.0, 160.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    let plans = build_frame_plan(rt.native_views(), rt.window_scale(), 0.0);
    assert_eq!(plans.len(), 1);
    let p = &plans[0];
    assert_eq!(p.view_id, slot.id());
    // Host [0, 40, 160, 100] clipped vertically by scroll viewport [0, 0, 200, 100] -> [0, 40, 160, 60].
    assert_eq!(p.clip_frame, [0.0, 40.0, 160.0, 60.0]);
    assert_eq!(p.inner_frame, [0.0, 0.0, 160.0, 100.0]);
    assert_eq!(p.radius, 10.0);
    assert!(!p.fully_occluded);
    // Popover [80, 20, 60, 40] overlaps visible clip [0, 40, 160, 60] on [80..140, 40..60]
    // -> clip-local cutout [80, 0, 60, 20] with top corners trimmed to 0 and bottom corners 8.
    let cp = p.clip_path.as_deref().expect("popover cutout clip-path");
    assert!(cp.starts_with("path(evenodd, 'M0 0H160V60H0Z "));
    assert!(cp.contains("M80 0H140V12A8 8 0 0 1 132 20H88A8 8 0 0 1 80 12V0Z"));
}

#[test]
fn focus_command_and_event_json_contract_round_trips() {
    let view = NativeViewId::from_raw(42).expect("non-zero id");

    let enter_fwd = rune_json::parse_owned(&responder_command_json(
        ResponderCommand::Enter { view, dir: FocusDir::Forward, seq: 7 },
    ))
    .expect("enter forward json");
    assert_eq!(enter_fwd, json!({ "kind": "enter", "id": "42", "backward": false, "seq": 7 }));

    let enter_bwd = rune_json::parse_owned(&responder_command_json(
        ResponderCommand::Enter { view, dir: FocusDir::Backward, seq: 8 },
    ))
    .expect("enter backward json");
    assert_eq!(enter_bwd, json!({ "kind": "enter", "id": "42", "backward": true, "seq": 8 }));

    let reclaim_one = rune_json::parse_owned(&responder_command_json(
        ResponderCommand::Reclaim { view: Some(view) },
    ))
    .expect("reclaim one json");
    assert_eq!(reclaim_one, json!({ "kind": "reclaim", "id": "42" }));

    let reclaim_any = rune_json::parse_owned(&responder_command_json(
        ResponderCommand::Reclaim { view: None },
    ))
    .expect("reclaim any json");
    assert_eq!(reclaim_any, json!({ "kind": "reclaim", "id": null }));

    assert_eq!(
        parse_focus_event(&json!({ "kind": "native_view_focus", "event": "entered", "id": "42", "seq": 7 })),
        Some(WebFocusSignal::Platform(PlatformFocusEvent::Entered { view, seq: 7 }))
    );
    assert_eq!(
        parse_focus_event(&json!({ "kind": "native_view_focus", "event": "refused", "id": 42, "seq": 9 })),
        Some(WebFocusSignal::Platform(PlatformFocusEvent::Refused { view, seq: 9 }))
    );
    assert_eq!(
        parse_focus_event(&json!({ "kind": "native_view_focus", "event": "clicked_in", "id": "42" })),
        Some(WebFocusSignal::Platform(PlatformFocusEvent::ClickedIn { view }))
    );
    assert_eq!(
        parse_focus_event(&json!({ "kind": "native_view_focus", "event": "tabbed_out", "id": "42", "backward": true })),
        Some(WebFocusSignal::Platform(PlatformFocusEvent::TabbedOut { view, dir: FocusDir::Backward }))
    );
    assert_eq!(
        parse_focus_event(&json!({ "kind": "native_view_focus", "event": "tabbed_out", "id": "42", "backward": false })),
        Some(WebFocusSignal::Platform(PlatformFocusEvent::TabbedOut { view, dir: FocusDir::Forward }))
    );
    assert_eq!(
        parse_focus_event(&json!({ "kind": "native_view_focus", "event": "blurred", "id": "42" })),
        Some(WebFocusSignal::Blurred { view })
    );

    // Invalid/malformed events return None.
    assert_eq!(parse_focus_event(&json!({ "event": "clicked_in", "id": "0" })), None);
    assert_eq!(parse_focus_event(&json!({ "event": "entered", "id": "42" })), None);
    assert_eq!(parse_focus_event(&json!({ "event": "unknown", "id": "42" })), None);
    assert_eq!(parse_focus_event(&json!({ "event": "clicked_in", "id": "abc" })), None);
}

#[test]
fn under_placement_omits_slot_clip_path_builds_shield_and_degrades_when_disallowed() {
    use super::plan::{SLOT_FLAG_UNDER, build_frame_plan_with_under, build_shield_clip_path};
    use crate::NativeViewPlacement;

    let slot_a = NativeView::new();
    let slot_b = NativeView::new();
    let make_under = |v: &NativeView, rect: [f32; 4], r: f32, inert: bool, occs: Vec<Occluder>| {
        NativeViewDraw::from_parts(
            rune_motion::NodeId(2),
            v.id(),
            rect,
            None,
            r,
            false,
            1.0,
            NativeViewPlacement::Under,
            inert,
            true,
            occs,
            v.downgrade(),
            None,
        )
    };

    let toolbar = Occluder::from_parts([20.0, 40.0, 300.0, 36.0], [0.0; 4], 0.9, None);
    let draw = make_under(
        &slot_a,
        [20.0, 40.0, 300.0, 200.0],
        12.0,
        false,
        vec![toolbar],
    );
    let draws = [draw.clone()];

    // When under-hosting is active, the slot sets `under = true` and leaves its own `clip_path`
    // empty (the canvas composites above it), while the shield punches `[20,40,300,200]` and keeps
    // the toolbar `[20,40,300,36]` clickable.
    let plans = build_frame_plan_with_under(&draws, 1.0, 0.0, true);
    assert_eq!(plans.len(), 1);
    assert!(plans[0].under);
    assert_eq!(plans[0].clip_path, None);
    assert!(!plans[0].fully_occluded);

    let mut nums = Vec::new();
    let mut clips = String::new();
    encode_slot_updates(&[], &plans, &[], false, &mut nums, &mut clips);
    assert_ne!(nums[12] as u32 & SLOT_FLAG_UNDER, 0);

    let shield = build_shield_clip_path(&draws, &plans, 1.0, 0.0, [800.0, 600.0])
        .expect("interactive under slot must emit shield clip-path");
    assert_eq!(
        shield,
        "path(evenodd, 'M0 0H800V600H0Z M20 40H320V228A12 12 0 0 1 308 240H32A12 12 0 0 1 20 228V40Z M20 40H320V76H20Z')"
    );

    // Unoccluded rounded under-slot preserves rounded corners on its shield hole.
    let unocc = [make_under(
        &slot_a,
        [10.0, 20.0, 100.0, 80.0],
        8.0,
        false,
        Vec::new(),
    )];
    let unocc_plans = build_frame_plan_with_under(&unocc, 1.0, 0.0, true);
    let unocc_shield =
        build_shield_clip_path(&unocc, &unocc_plans, 1.0, 0.0, [400.0, 300.0]).expect("shield");
    assert!(unocc_shield.starts_with("path(evenodd, 'M0 0H400V300H0Z "));
    assert!(unocc_shield.contains("A8 8 0 0 1"));

    // Inert (e.g. behind a modal) or fully occluded under-slot produces no shield hole.
    let inert = [make_under(
        &slot_a,
        [20.0, 40.0, 300.0, 200.0],
        0.0,
        true,
        Vec::new(),
    )];
    let inert_plans = build_frame_plan_with_under(&inert, 1.0, 0.0, true);
    assert_eq!(
        build_shield_clip_path(&inert, &inert_plans, 1.0, 0.0, [800.0, 600.0]),
        None
    );

    let full_scrim = Occluder::from_parts([20.0, 40.0, 300.0, 200.0], [0.0; 4], 0.5, None);
    let covered = [make_under(
        &slot_a,
        [20.0, 40.0, 300.0, 200.0],
        0.0,
        false,
        vec![full_scrim],
    )];
    let covered_plans = build_frame_plan_with_under(&covered, 1.0, 0.0, true);
    assert!(covered_plans[0].fully_occluded);
    assert_eq!(
        build_shield_clip_path(&covered, &covered_plans, 1.0, 0.0, [800.0, 600.0]),
        None
    );

    // Fullscreen unoccluded under-slot collapses the shield to `inset(50%)`.
    let fs = [make_under(
        &slot_a,
        [0.0, 0.0, 800.0, 600.0],
        0.0,
        false,
        Vec::new(),
    )];
    let fs_plans = build_frame_plan_with_under(&fs, 1.0, 0.0, true);
    assert_eq!(
        build_shield_clip_path(&fs, &fs_plans, 1.0, 0.0, [800.0, 600.0]).as_deref(),
        Some("inset(50%)")
    );

    // Overlapping under-slots fall back to disjoint `nonzero` shield rectangles (no parity flip).
    let overlap = [
        make_under(&slot_a, [0.0, 0.0, 120.0, 100.0], 0.0, false, Vec::new()),
        make_under(&slot_b, [80.0, 0.0, 120.0, 100.0], 0.0, false, Vec::new()),
    ];
    let ov_plans = build_frame_plan_with_under(&overlap, 1.0, 0.0, true);
    let ov_shield =
        build_shield_clip_path(&overlap, &ov_plans, 1.0, 0.0, [400.0, 100.0]).expect("ov shield");
    assert_eq!(ov_shield, "path(nonzero, 'M200 0H400V100H200Z')");

    // Disallowing under-hosting (opaque 2D/WebGL2 fallback) degrades to `Above` with clip-path.
    let degraded = build_frame_plan_with_under(&draws, 1.0, 0.0, false);
    assert!(!degraded[0].under);
    assert!(
        degraded[0]
            .clip_path
            .as_deref()
            .is_some_and(|c| c.starts_with("path(evenodd,"))
    );
    assert_eq!(
        build_shield_clip_path(&draws, &degraded, 1.0, 0.0, [800.0, 600.0]),
        None
    );
    encode_slot_updates(&plans, &degraded, &[], false, &mut nums, &mut clips);
    let flags = nums[12] as u32;
    assert_eq!(flags & SLOT_FLAG_UNDER, 0);
    assert_ne!(flags & SLOT_FLAG_CLIP_PATH_CHANGED, 0);
    assert_ne!(flags & SLOT_FLAG_HAS_CLIP_PATH, 0);

    // Dynamic WebGPU alpha target truth table.
    use crate::platform::web_math::web_under_alpha_target;
    use rune_gpu::{Backend, CompositeAlphaMode};
    assert_eq!(
        web_under_alpha_target(
            Backend::BrowserWebGpu,
            false,
            CompositeAlphaMode::Opaque,
            true
        ),
        Some(CompositeAlphaMode::PreMultiplied)
    );
    assert_eq!(
        web_under_alpha_target(
            Backend::BrowserWebGpu,
            false,
            CompositeAlphaMode::PreMultiplied,
            true
        ),
        None
    );
    assert_eq!(
        web_under_alpha_target(
            Backend::BrowserWebGpu,
            false,
            CompositeAlphaMode::PreMultiplied,
            false
        ),
        Some(CompositeAlphaMode::Opaque)
    );
    assert_eq!(
        web_under_alpha_target(
            Backend::BrowserWebGpu,
            true,
            CompositeAlphaMode::PreMultiplied,
            false
        ),
        None
    );
    assert_eq!(
        web_under_alpha_target(Backend::Gl, false, CompositeAlphaMode::Opaque, true),
        None
    );
}

#[test]
fn under_shield_preserves_rounded_corners_with_occluders_and_overlap() {
    use super::plan::{build_frame_plan_with_under, build_shield_clip_path};
    use crate::NativeViewPlacement;

    let slot_a = NativeView::new();
    let slot_b = NativeView::new();
    let make_under = |v: &NativeView, rect: [f32; 4], r: f32, occs: Vec<Occluder>| {
        NativeViewDraw::from_parts(
            rune_motion::NodeId(2),
            v.id(),
            rect,
            None,
            r,
            false,
            1.0,
            NativeViewPlacement::Under,
            false,
            true,
            occs,
            v.downgrade(),
            None,
        )
    };
    let parse_nonzero_rects = |s: &str| -> Vec<[f64; 4]> {
        let inner = s
            .strip_prefix("path(nonzero, '")
            .and_then(|t| t.strip_suffix("')"))
            .unwrap_or_else(|| panic!("expected nonzero path, got {s}"));
        inner
            .split('M')
            .skip(1)
            .map(|seg| {
                let (x0, rest) = seg.trim().split_once(' ').unwrap();
                let (y0, rest) = rest.split_once('H').unwrap();
                let (x1, rest) = rest.split_once('V').unwrap();
                let (y1, _) = rest.split_once('H').unwrap();
                [x0.parse().unwrap(), y0.parse().unwrap(), x1.parse().unwrap(), y1.parse().unwrap()]
            })
            .collect()
    };
    let in_shield = |rects: &[[f64; 4]], x: f64, y: f64| {
        rects.iter().any(|r| x >= r[0] && x <= r[2] && y >= r[1] && y <= r[3])
    };

    // 1. Centered occluder touching no corners keeps all four rounded arcs in `evenodd`.
    let pill = Occluder::from_parts([120.0, 120.0, 80.0, 32.0], [16.0; 4], 0.9, None);
    let centered = [make_under(&slot_a, [20.0, 40.0, 300.0, 200.0], 12.0, vec![pill])];
    let c_plans = build_frame_plan_with_under(&centered, 1.0, 0.0, true);
    let c_shield = build_shield_clip_path(&centered, &c_plans, 1.0, 0.0, [800.0, 600.0]).unwrap();
    assert!(c_shield.starts_with("path(evenodd, "));
    assert_eq!(c_shield.matches("A12 12 0 0 1").count(), 4);

    // 2. Occluder partially overlapping a rounded corner falls back to conservative `nonzero`
    //    that shields all four visually opaque corners without parity inversion.
    let badge = Occluder::from_parts([4.0, 4.0, 20.0, 12.0], [0.0; 4], 0.9, None);
    let partial = [make_under(&slot_a, [0.0, 0.0, 120.0, 100.0], 12.0, vec![badge])];
    let p_plans = build_frame_plan_with_under(&partial, 1.0, 0.0, true);
    let p_shield = build_shield_clip_path(&partial, &p_plans, 1.0, 0.0, [400.0, 300.0]).unwrap();
    let p_rects = parse_nonzero_rects(&p_shield);
    for (cx, cy) in [(1.0, 1.0), (119.0, 1.0), (119.0, 99.0), (1.0, 99.0), (10.0, 10.0)] {
        assert!(in_shield(&p_rects, cx, cy), "corner/badge ({cx}, {cy}) must stay shielded: {p_shield}");
    }
    assert!(!in_shield(&p_rects, 60.0, 50.0), "uncovered interior must stay clickable");

    // 3. Overlapping rounded under-slots keep their exposed outer corners shielded in `nonzero`.
    let overlap = [
        make_under(&slot_a, [0.0, 0.0, 120.0, 100.0], 12.0, Vec::new()),
        make_under(&slot_b, [80.0, 0.0, 120.0, 100.0], 12.0, Vec::new()),
    ];
    let o_plans = build_frame_plan_with_under(&overlap, 1.0, 0.0, true);
    let o_shield = build_shield_clip_path(&overlap, &o_plans, 1.0, 0.0, [400.0, 100.0]).unwrap();
    let o_rects = parse_nonzero_rects(&o_shield);
    for (cx, cy) in [(1.0, 1.0), (1.0, 99.0), (199.0, 1.0), (199.0, 99.0)] {
        assert!(in_shield(&o_rects, cx, cy), "outer corner ({cx}, {cy}) must stay shielded: {o_shield}");
    }
    assert!(!in_shield(&o_rects, 100.0, 50.0), "uncovered overlap center must stay clickable");
}

#[test]
fn rounded_ancestor_clip_emits_css_inset_composes_with_occluders_and_clears() {
    use crate::NativeViewRoundedClip;

    let slot = NativeView::new();
    let card = NativeViewRoundedClip { rect: [0.0, 0.0, 400.0, 400.0], radii: [24.0; 4] };
    // Bottom-flush child at 2x DPR: [0, 40, 200, 160] CSS px inside [0, 0, 200, 200] card (r=12).
    let draw = make_draw(&slot, [0.0, 80.0, 400.0, 320.0], None, 0.0, 1.0, false, Vec::new())
        .with_rounded_clip(Some(card));
    let plan = WebSlotPlan::from_draw(&draw, 2.0, 0.0, 1).expect("rounded clip plan");
    assert_eq!(
        plan.clip_path.as_deref(),
        Some("inset(-40px 0px 0px 0px round 12px 12px 12px 12px)")
    );

    // Disjoint interior occluder stays in single evenodd SVG path with rounded outer subpath.
    let mid_occ = Occluder::from_parts([80.0, 120.0, 120.0, 80.0], [0.0; 4], 1.0, Some(Color::WHITE));
    let occ_draw = make_draw(&slot, [0.0, 80.0, 400.0, 320.0], None, 0.0, 1.0, false, vec![mid_occ])
        .with_rounded_clip(Some(card));
    let occ_plan = WebSlotPlan::from_draw(&occ_draw, 2.0, 0.0, 1).expect("evenodd plan");
    let occ_cp = occ_plan.clip_path.as_deref().expect("clip path");
    assert!(occ_cp.starts_with("path(evenodd, 'M12 -40"), "got {occ_cp}");

    // Occluder overlapping bottom-right rounded corner switches to parity-safe nonzero path.
    let corner_occ = Occluder::from_parts([360.0, 360.0, 40.0, 40.0], [0.0; 4], 1.0, Some(Color::WHITE));
    let corner_draw = make_draw(&slot, [0.0, 80.0, 400.0, 320.0], None, 0.0, 1.0, false, vec![corner_occ])
        .with_rounded_clip(Some(card));
    let corner_plan = WebSlotPlan::from_draw(&corner_draw, 2.0, 0.0, 1).expect("nonzero plan");
    assert!(corner_plan.clip_path.as_deref().is_some_and(|s| s.starts_with("path(nonzero, '")));

    // Cleared rounded_clip resets clip_path to None and encodes a clear flag.
    let cleared_draw = make_draw(&slot, [0.0, 80.0, 400.0, 320.0], None, 0.0, 1.0, false, Vec::new());
    let cleared_plan = WebSlotPlan::from_draw(&cleared_draw, 2.0, 0.0, 1).expect("cleared plan");
    assert_eq!(cleared_plan.clip_path, None);
    let (mut nums, mut clips) = (Vec::new(), String::new());
    encode_slot_updates(&[plan], &[cleared_plan], &[], false, &mut nums, &mut clips);
    assert_eq!(nums.len(), SLOT_UPDATE_STRIDE);
    let flags = nums[12] as u32;
    assert_ne!(flags & SLOT_FLAG_CLIP_PATH_CHANGED, 0);
    assert_eq!(flags & SLOT_FLAG_HAS_CLIP_PATH, 0);
    assert!(clips.is_empty());
}

#[test]
fn under_view_propagates_rounded_ancestor_clip_to_slot_and_shield() {
    use super::plan::{SLOT_FLAG_UNDER, build_frame_plan_with_under, build_shield_clip_path};
    use crate::{NativeViewPlacement, NativeViewRoundedClip};

    let slot = NativeView::new();
    let card = NativeViewRoundedClip { rect: [0.0, 0.0, 200.0, 200.0], radii: [24.0; 4] };
    let occ = Occluder::from_parts([40.0, 60.0, 60.0, 40.0], [0.0; 4], 1.0, None);
    // Bottom-flush at 2x DPR: [0, 20, 100, 80] CSS px inside [0, 0, 100, 100] card (r=12).
    let draw = NativeViewDraw::from_parts(
        rune_motion::NodeId(3),
        slot.id(),
        [0.0, 40.0, 200.0, 160.0],
        None,
        0.0,
        false,
        1.0,
        NativeViewPlacement::Under,
        false,
        true,
        vec![occ],
        slot.downgrade(),
        None,
    )
    .with_rounded_clip(Some(card));
    let plans = build_frame_plan_with_under(&[draw.clone()], 2.0, 10.0, true);
    assert!(plans[0].under);
    assert_eq!(
        plans[0].clip_path.as_deref(),
        Some("inset(-20px 0px 0px 0px round 12px 12px 12px 12px)")
    );
    let (mut nums, mut clips) = (Vec::new(), String::new());
    encode_slot_updates(&[], &plans, &[], false, &mut nums, &mut clips);
    let flags = nums[12] as u32;
    assert_ne!(flags & SLOT_FLAG_UNDER, 0);
    assert_ne!(flags & SLOT_FLAG_HAS_CLIP_PATH, 0);
    assert_ne!(flags & SLOT_FLAG_CLIP_PATH_CHANGED, 0);
    assert_eq!(clips, "inset(-20px 0px 0px 0px round 12px 12px 12px 12px)");

    // Shield preserves the two flush bottom corners in `evenodd` and excludes the centered occluder.
    let shield = build_shield_clip_path(&[draw.clone()], &plans, 2.0, 10.0, [400.0, 300.0])
        .expect("shield");
    assert!(shield.starts_with("path(evenodd, 'M0 0H400V300H0Z "), "got {shield}");
    assert_eq!(shield.matches("A12 12 0 0 1").count(), 2, "got {shield}");

    // Fullscreen square Under view inside a flush rounded card keeps all 4 corners shielded.
    let fs_card = NativeViewRoundedClip { rect: [0.0, 0.0, 200.0, 200.0], radii: [16.0; 4] };
    let mut fs_draw = draw.clone();
    fs_draw.rect = [0.0, 0.0, 200.0, 200.0];
    fs_draw.occluders.clear();
    fs_draw.rounded_clip = Some(fs_card);
    let fs_plans = build_frame_plan_with_under(&[fs_draw.clone()], 1.0, 0.0, true);
    let fs_shield = build_shield_clip_path(&[fs_draw], &fs_plans, 1.0, 0.0, [200.0, 200.0])
        .expect("fullscreen rounded shield");
    assert_ne!(fs_shield, "inset(50%)");
    assert_eq!(fs_shield.matches("A16 16 0 0 1").count(), 4, "got {fs_shield}");

    // Partially trimmed ancestor corner falls back to `nonzero` and keeps clipped pixels shielded.
    let mut partial = draw.clone();
    partial.rect = [0.0, 0.0, 200.0, 200.0];
    partial.clip = Some([0.0, 10.0, 200.0, 190.0]);
    partial.occluders.clear();
    partial.rounded_clip = Some(card);
    let p_plans = build_frame_plan_with_under(&[partial.clone()], 1.0, 0.0, true);
    let p_shield = build_shield_clip_path(&[partial], &p_plans, 1.0, 0.0, [400.0, 300.0])
        .expect("partial shield");
    let inner = p_shield
        .strip_prefix("path(nonzero, '")
        .and_then(|s| s.strip_suffix("')"))
        .unwrap_or_else(|| panic!("expected nonzero shield, got {p_shield}"));
    let rects: Vec<[f64; 4]> = inner
        .split('M')
        .skip(1)
        .map(|seg| {
            let (x0, r) = seg.trim().split_once(' ').unwrap();
            let (y0, r) = r.split_once('H').unwrap();
            let (x1, r) = r.split_once('V').unwrap();
            let (y1, _) = r.split_once('H').unwrap();
            [x0.parse().unwrap(), y0.parse().unwrap(), x1.parse().unwrap(), y1.parse().unwrap()]
        })
        .collect();
    let covered = |x: f64, y: f64| {
        rects.iter().any(|r| x >= r[0] && x <= r[2] && y >= r[1] && y <= r[3])
    };
    assert!(covered(2.0, 11.0), "clipped partial top-left corner must stay shielded: {p_shield}");
    assert!(covered(198.0, 11.0), "clipped partial top-right corner must stay shielded: {p_shield}");
    assert!(!covered(100.0, 100.0), "uncovered interior must remain interactive: {p_shield}");

    // Clearing rounded_clip clears the Under slot clip-path again.
    let cleared = build_frame_plan_with_under(&[draw.with_rounded_clip(None)], 2.0, 10.0, true);
    assert_eq!(cleared[0].clip_path, None);
}

#[test]
fn web_rounded_clip_preserves_rounded_occluder_radii_on_corner_overlap() {
    use crate::NativeViewRoundedClip;

    let slot = NativeView::new();
    let card = NativeViewRoundedClip { rect: [0.0, 0.0, 200.0, 200.0], radii: [12.0; 4] };

    // Same-bounds overlay with larger radius sits inside `card`: exact even-odd arcs stay visible.
    let more_rounded = Occluder::from_parts([0.0, 0.0, 200.0, 200.0], [40.0; 4], 1.0, None);
    let draw = make_draw(&slot, [0.0, 0.0, 200.0, 200.0], None, 0.0, 1.0, false, vec![more_rounded])
        .with_rounded_clip(Some(card));
    let cp = WebSlotPlan::from_draw(&draw, 1.0, 0.0, 1).unwrap().clip_path.unwrap();
    assert!(cp.starts_with("path(evenodd, '"), "expected exact evenodd, got {cp}");
    assert_eq!(cp.matches("A12 12 0 0 1").count(), 4, "got {cp}");
    assert_eq!(cp.matches("A40 40 0 0 1").count(), 4, "got {cp}");

    // Same-bounds overlay with equal or smaller radius completely hides the view.
    for r in [8.0, 12.0] {
        let occ = Occluder::from_parts([0.0, 0.0, 200.0, 200.0], [r; 4], 1.0, None);
        let d = make_draw(&slot, [0.0, 0.0, 200.0, 200.0], None, 0.0, 1.0, false, vec![occ])
            .with_rounded_clip(Some(card));
        assert_eq!(
            WebSlotPlan::from_draw(&d, 1.0, 0.0, 1).unwrap().clip_path.as_deref(),
            Some("inset(50%)")
        );
    }

    // Mixed corners: sharp TL pokes outside `card` (forcing nonzero), while TR/BR/BL (r=40 > 12)
    // still preserve their visible corner crescents instead of hiding the whole view.
    let mixed = Occluder::from_parts([0.0, 0.0, 200.0, 200.0], [0.0, 40.0, 40.0, 40.0], 1.0, None);
    let m_draw = make_draw(&slot, [0.0, 0.0, 200.0, 200.0], None, 0.0, 1.0, false, vec![mixed])
        .with_rounded_clip(Some(card));
    let m_cp = WebSlotPlan::from_draw(&m_draw, 1.0, 0.0, 1).unwrap().clip_path.unwrap();
    let inner = m_cp
        .strip_prefix("path(nonzero, '")
        .and_then(|s| s.strip_suffix("')"))
        .unwrap_or_else(|| panic!("expected nonzero path, got {m_cp}"));
    let rects: Vec<[f64; 4]> = inner
        .split('M')
        .skip(1)
        .map(|seg| {
            let (x0, r) = seg.trim().split_once(' ').unwrap();
            let (y0, r) = r.split_once('H').unwrap();
            let (x1, r) = r.split_once('V').unwrap();
            let (y1, _) = r.split_once('H').unwrap();
            [x0.parse().unwrap(), y0.parse().unwrap(), x1.parse().unwrap(), y1.parse().unwrap()]
        })
        .collect();
    let visible = |x: f64, y: f64| {
        rects.iter().any(|r| x >= r[0] && x <= r[2] && y >= r[1] && y <= r[3])
    };
    assert!(!visible(1.0, 1.0), "TL corner spandrel must stay hidden");
    assert!(!visible(100.0, 100.0), "occluded center must stay hidden");
    assert!(visible(185.0, 5.0), "TR crescent between r=12 and r=40 must stay visible");
    assert!(visible(185.0, 195.0), "BR crescent between r=12 and r=40 must stay visible");
    assert!(visible(15.0, 195.0), "BL crescent between r=12 and r=40 must stay visible");
}

#[test]
fn overlapping_rounded_occluders_preserve_visible_rounded_card_corners() {
    use crate::NativeViewRoundedClip;

    let slot = NativeView::new();
    let card = NativeViewRoundedClip { rect: [0.0, 0.0, 200.0, 200.0], radii: [12.0; 4] };
    let overlay = Occluder::from_parts([0.0, 0.0, 200.0, 200.0], [40.0; 4], 1.0, None);
    let cutout = ClipCutout { rect: [0.0, 0.0, 200.0, 200.0], radii: [40.0; 4] };
    assert_eq!(
        super::super::cutout::plan_mask(200.0, 200.0, &[cutout, cutout]),
        MaskPlan::FullyOccluded
    );

    // Two identical radius-40 overlays over a radius-12 card cover its bounding box, yet all
    // four corner crescents between r=12 and r=40 must remain visible and not fully occluded.
    let draw = make_draw(
        &slot,
        [0.0, 0.0, 200.0, 200.0],
        None,
        0.0,
        1.0,
        false,
        vec![overlay, overlay],
    )
    .with_rounded_clip(Some(card));
    let plan = WebSlotPlan::from_draw(&draw, 1.0, 0.0, 1).expect("slot plan");
    assert!(!plan.fully_occluded, "visible rounded card corners must not mark slot occluded");
    let cp = plan.clip_path.as_deref().expect("nonzero clip-path");
    let inner = cp
        .strip_prefix("path(nonzero, '")
        .and_then(|s| s.strip_suffix("')"))
        .unwrap_or_else(|| panic!("expected nonzero path, got {cp}"));
    let rects: Vec<[f64; 4]> = inner
        .split('M')
        .skip(1)
        .map(|seg| {
            let (x0, r) = seg.trim().split_once(' ').unwrap();
            let (y0, r) = r.split_once('H').unwrap();
            let (x1, r) = r.split_once('V').unwrap();
            let (y1, _) = r.split_once('H').unwrap();
            [x0.parse().unwrap(), y0.parse().unwrap(), x1.parse().unwrap(), y1.parse().unwrap()]
        })
        .collect();
    let visible = |x: f64, y: f64| {
        rects.iter().any(|r| x >= r[0] && x <= r[2] && y >= r[1] && y <= r[3])
    };
    for (x, y) in [(15.0, 5.0), (185.0, 5.0), (185.0, 195.0), (15.0, 195.0)] {
        assert!(visible(x, y), "corner crescent ({x}, {y}) must stay visible: {cp}");
    }
    for (x, y) in [(1.0, 1.0), (199.0, 1.0), (199.0, 199.0), (1.0, 199.0), (100.0, 100.0)] {
        assert!(!visible(x, y), "outer spandrel or occluded center ({x}, {y}) must stay hidden");
    }

    // Overlapping overlays that actually cover the radius-12 card still collapse cleanly.
    for radii in [[12.0; 4], [8.0; 4]] {
        let cover = Occluder::from_parts([0.0, 0.0, 200.0, 200.0], radii, 1.0, None);
        let hidden_draw = make_draw(
            &slot,
            [0.0, 0.0, 200.0, 200.0],
            None,
            0.0,
            1.0,
            false,
            vec![cover, cover],
        )
        .with_rounded_clip(Some(card));
        let hidden = WebSlotPlan::from_draw(&hidden_draw, 1.0, 0.0, 1).expect("hidden plan");
        assert!(hidden.fully_occluded);
        assert_eq!(hidden.clip_path.as_deref(), Some("inset(50%)"));
    }

    // A sharp full-cover occluder paired with a rounded overlay stays hidden.
    let sharp = Occluder::from_parts([0.0, 0.0, 200.0, 200.0], [0.0; 4], 1.0, None);
    let mixed_draw = make_draw(
        &slot,
        [0.0, 0.0, 200.0, 200.0],
        None,
        0.0,
        1.0,
        false,
        vec![overlay, sharp],
    )
    .with_rounded_clip(Some(card));
    let mixed = WebSlotPlan::from_draw(&mixed_draw, 1.0, 0.0, 1).expect("mixed plan");
    assert!(mixed.fully_occluded);
    assert_eq!(mixed.clip_path.as_deref(), Some("inset(50%)"));
}
