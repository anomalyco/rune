//! Pure-Rust deterministic unit tests for web (`wasm32`) `El::native_view` frame planning,
//! CSS `clip-path` occlusion masks, document-mode vertical offsets, z-index stacking, and the
//! Rust <-> `bridge.js` JSON focus/sync contract.

use serde_json::json;

use crate::{Color, Cx, El, Env, NativeView, NativeViewDraw, Occluder, Runtime, ScrollSpec, col, el};

use super::super::cutout::{ClipCutout, MaskPlan};
use super::super::focus::{FocusDir, PlatformFocusEvent, ResponderCommand};
use super::super::NativeViewId;
use super::plan::{
    WebFocusSignal, WebSlotPlan, build_frame_plan, css_clip_path, parse_focus_event,
    responder_command_json, to_json,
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
    NativeViewDraw {
        id: rune_motion::NodeId(1),
        view_id: view.id(),
        rect,
        clip,
        radius,
        continuous: false,
        opacity,
        placement: crate::NativeViewPlacement::Above,
        inert,
        ignores_invert_colors: true,
        occluders,
        weak: view.downgrade(),
        punch_at: None,
    }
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
    let occ = Occluder {
        rect: [60.0, 120.0, 80.0, 40.0],
        radii: [0.0; 4],
        alpha: 1.0,
        color: Some(Color::WHITE),
    };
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
    let occ_a = Occluder {
        rect: [20.0, 20.0, 50.0, 50.0],
        radii: [0.0; 4],
        alpha: 1.0,
        color: Some(Color::WHITE),
    };
    let occ_b = Occluder {
        rect: [40.0, 30.0, 50.0, 50.0],
        radii: [0.0; 4],
        alpha: 1.0,
        color: Some(Color::WHITE),
    };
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
    let full = Occluder {
        rect: [0.0, 0.0, 100.0, 100.0],
        radii: [0.0; 4],
        alpha: 1.0,
        color: Some(Color::WHITE),
    };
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

    let parsed: serde_json::Value = serde_json::from_str(&to_json(&plans)).expect("valid json");
    let arr = parsed.as_array().expect("json array");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["id"], b.id().get().to_string());
    assert_eq!(arr[0]["c"], json!([10.0, 10.0, 60.0, 40.0]));
    assert_eq!(arr[0]["i"], json!([0.0, 0.0, 60.0, 40.0]));
    assert_eq!(arr[0]["r"], json!(6.0));
    assert_eq!(arr[0]["o"], json!(0.5));
    assert_eq!(arr[0]["in"], json!(true));
    assert_eq!(arr[0]["z"], json!(1));

    // Default fields are omitted on plain slot `a`.
    assert_eq!(arr[1]["id"], a.id().get().to_string());
    assert!(arr[1].get("r").is_none());
    assert!(arr[1].get("o").is_none());
    assert!(arr[1].get("in").is_none());
    assert!(arr[1].get("occ").is_none());
    assert!(arr[1].get("cp").is_none());
    assert_eq!(arr[1]["z"], json!(2));

    assert_eq!(to_json(&[]), "[]");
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

    let enter_fwd: serde_json::Value = serde_json::from_str(&responder_command_json(
        ResponderCommand::Enter { view, dir: FocusDir::Forward, seq: 7 },
    ))
    .expect("enter forward json");
    assert_eq!(enter_fwd, json!({ "kind": "enter", "id": "42", "backward": false, "seq": 7 }));

    let enter_bwd: serde_json::Value = serde_json::from_str(&responder_command_json(
        ResponderCommand::Enter { view, dir: FocusDir::Backward, seq: 8 },
    ))
    .expect("enter backward json");
    assert_eq!(enter_bwd, json!({ "kind": "enter", "id": "42", "backward": true, "seq": 8 }));

    let reclaim_one: serde_json::Value = serde_json::from_str(&responder_command_json(
        ResponderCommand::Reclaim { view: Some(view) },
    ))
    .expect("reclaim one json");
    assert_eq!(reclaim_one, json!({ "kind": "reclaim", "id": "42" }));

    let reclaim_any: serde_json::Value = serde_json::from_str(&responder_command_json(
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