use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rune_paint::{
    MAX_SPATIAL_NODES, SPATIAL_FLAG_HAS_FADE, SPATIAL_FLAG_HAS_OPACITY,
    SPATIAL_FLAG_HAS_ROUND_CLIP, SpatialNode, pack_clip_radii, pack_fade,
};

use crate::app::CloseResponse;
use crate::el::Cursor;
use crate::overlay::{Availability, OverlaySpec};
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::{ClipCurve, Instance, KIND_RECT, NO_CLIP};
use crate::{
    Align, AnyWindowSpec, App, AppSpec, CaptureError, Color, CommittedOutcome, DisplayTarget,
    KeyPolicy, Mods, OverlayInput, OverlayLevel, OverlayOptions, OverlayPlacement, PointerButton,
    PresentedOutcome, ResizeAnchor, ResizeEdge, ScreenEdge, WindowOptions, WindowSpec, el,
};

use super::compose::{
    ChromeStyle, build_window_instances, composite_bgra_over, content_rect_px,
    padded_shadow_bounds_px, shift_window_spatial_nodes,
};
use super::host::InCanvasManager;
use super::machine::{
    InteractionEffect, InteractionEvent, InteractionState, MoveConstraints, step,
};
use super::overlay::{PendingWebOverlay, WebOverlayDefaults};
use super::{
    CORNER_RADIUS, FrameMetrics, HitRegion, TITLEBAR_HEIGHT, anchored_outer_rect,
    apply_resize_edge, center_origin, clamp_content_size, clamp_origin, default_cascade_origin,
};

fn test_manager(size: (f32, f32), scale: f32) -> (InCanvasManager, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let mgr = InCanvasManager::new(
        "main",
        size,
        scale,
        true,
        Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }),
        Arc::new(|| {}),
    );
    (mgr, wakes)
}

fn plain_spec(key: &str, size: (f32, f32)) -> WindowSpec<()> {
    WindowSpec::new(key, AppSpec::new("Test", size, || (), |_, _| el().w_full().h_full().fill(Color::WHITE)))
}

#[test]
fn chrome_hit_test_priority_close_corners_edges_titlebar_content() {
    let metrics = FrameMetrics { titled: true, resizable: true };
    let outer = [100.0, 50.0, 300.0, 228.0];

    let close = metrics.close_button_rect(outer).expect("titled window has close button");
    let close_center = (close[0] + close[2] * 0.5, close[1] + close[3] * 0.5);
    assert_eq!(metrics.hit_test(outer, close_center), Some(HitRegion::CloseButton));
    assert_eq!(metrics.hit_test(outer, (101.0, 51.0)), Some(HitRegion::Resize(ResizeEdge::NorthWest)));
    assert_eq!(metrics.hit_test(outer, (399.0, 51.0)), Some(HitRegion::Resize(ResizeEdge::NorthEast)));
    assert_eq!(metrics.hit_test(outer, (101.0, 276.0)), Some(HitRegion::Resize(ResizeEdge::SouthWest)));
    assert_eq!(metrics.hit_test(outer, (399.0, 276.0)), Some(HitRegion::Resize(ResizeEdge::SouthEast)));
    assert_eq!(metrics.hit_test(outer, (200.0, 51.0)), Some(HitRegion::Resize(ResizeEdge::North)));
    assert_eq!(metrics.hit_test(outer, (200.0, 276.0)), Some(HitRegion::Resize(ResizeEdge::South)));
    assert_eq!(metrics.hit_test(outer, (101.0, 150.0)), Some(HitRegion::Resize(ResizeEdge::West)));
    assert_eq!(metrics.hit_test(outer, (399.0, 150.0)), Some(HitRegion::Resize(ResizeEdge::East)));
    assert_eq!(metrics.hit_test(outer, (200.0, 65.0)), Some(HitRegion::TitleBar));
    assert_eq!(metrics.hit_test(outer, (200.0, 120.0)), Some(HitRegion::Content));
    assert_eq!(metrics.hit_test(outer, (99.0, 120.0)), None);

    let bare = FrameMetrics::borderless();
    assert_eq!(bare.close_button_rect(outer), None);
    assert_eq!(bare.hit_test(outer, (101.0, 51.0)), Some(HitRegion::Content));
}

#[test]
fn bounds_clamping_keeps_titlebar_reachable_and_resize_respects_limits() {
    let canvas = (800.0, 600.0);
    // Title bar top never goes negative or below the bottom of the canvas.
    let (x, y) = clamp_origin((-900.0, -50.0), (300.0, 200.0), canvas, true);
    assert!(x + 300.0 >= 48.0 - 1e-3);
    assert_eq!(y, 0.0);
    let (x2, y2) = clamp_origin((1200.0, 900.0), (300.0, 200.0), canvas, true);
    assert!(x2 <= 800.0 - 48.0 + 1e-3);
    assert!((y2 - (600.0 - TITLEBAR_HEIGHT)).abs() < 1e-3);

    // Non-finite inputs clamp cleanly.
    let c = clamp_content_size((f32::NAN, -10.0), (120.0, 80.0), Some((400.0, 300.0)), None);
    assert_eq!(c, (120.0, 80.0));

    // Aspect ratio is maintained inside min/max.
    let ar = clamp_content_size((300.0, 100.0), (100.0, 100.0), Some((400.0, 400.0)), Some((2.0, 1.0)));
    assert!((ar.0 / ar.1 - 2.0).abs() < 1e-3);

    // West edge resize pins the right edge and respects min width.
    let start = [200.0, 100.0, 300.0, 200.0 + TITLEBAR_HEIGHT];
    let shrunk = apply_resize_edge(start, ResizeEdge::West, (250.0, 0.0), canvas, (180.0, 100.0), None, None, true);
    assert_eq!(shrunk[2], 180.0);
    assert!((shrunk[0] + shrunk[2] - 500.0).abs() < 1e-3);

    // Resize anchor pins bottom-right when growing.
    let anchored = anchored_outer_rect([100.0, 100.0, 200.0, 128.0], (260.0, 140.0), ResizeAnchor::BottomRight, true);
    assert!((anchored[0] + anchored[2] - 300.0).abs() < 1e-3);
    assert!((anchored[1] + anchored[3] - 228.0).abs() < 1e-3);

    // Cascade wraps cleanly inside small canvases.
    let o0 = default_cascade_origin((200.0, 150.0), canvas, 0, true);
    let o1 = default_cascade_origin((200.0, 150.0), canvas, 1, true);
    assert!(o1.0 > o0.0 && o1.1 > o0.1);
}

#[test]
fn interaction_machine_drag_resize_close_press_and_cancel() {
    let mut state = InteractionState::Idle;
    let frame = [100.0, 80.0, 320.0, 240.0];
    let constraints = MoveConstraints {
        canvas: (800.0, 600.0),
        min_content: (160.0, 100.0),
        max_content: Some((500.0, 400.0)),
        aspect: None,
        titled: true,
        close_rect: Some([396.0, 85.0, 18.0, 18.0]),
    };

    // Drag moves window and clamps top to 0.
    let down: Vec<_> = step(&mut state, InteractionEvent::PointerDown { slot: 0, hit: HitRegion::TitleBar, pos: (150.0, 90.0), frame }).into_iter().collect();
    assert!(down.contains(&InteractionEffect::Focus(0)));
    assert!(down.contains(&InteractionEffect::SetCursor(Cursor::Grabbing)));
    let mv: Vec<_> = step(&mut state, InteractionEvent::PointerMove { pos: (200.0, -40.0), constraints }).into_iter().collect();
    assert!(mv.contains(&InteractionEffect::SetFrame { slot: 0, frame: [150.0, 0.0, 320.0, 240.0] }));
    let _ = step(&mut state, InteractionEvent::PointerUp { pos: (200.0, -40.0), close_rect: None });
    assert_eq!(state, InteractionState::Idle);

    // Close button press released outside cancels without closing.
    let _ = step(&mut state, InteractionEvent::PointerDown { slot: 1, hit: HitRegion::CloseButton, pos: (405.0, 92.0), frame });
    assert_eq!(state.close_pressed_slot(), Some(1));
    let _ = step(&mut state, InteractionEvent::PointerMove { pos: (200.0, 92.0), constraints });
    assert_eq!(state.close_pressed_slot(), None);
    let up_out: Vec<_> = step(&mut state, InteractionEvent::PointerUp { pos: (200.0, 92.0), close_rect: constraints.close_rect }).into_iter().collect();
    assert!(!up_out.contains(&InteractionEffect::RequestClose(1)));

    // Close button press released inside emits RequestClose.
    let _ = step(&mut state, InteractionEvent::PointerDown { slot: 1, hit: HitRegion::CloseButton, pos: (405.0, 92.0), frame });
    let up_in: Vec<_> = step(&mut state, InteractionEvent::PointerUp { pos: (405.0, 92.0), close_rect: constraints.close_rect }).into_iter().collect();
    assert!(up_in.contains(&InteractionEffect::RequestClose(1)));
    assert_eq!(state, InteractionState::Idle);

    // WindowRemoved resets active interaction on matching slot only.
    let _ = step(&mut state, InteractionEvent::PointerDown { slot: 2, hit: HitRegion::Resize(ResizeEdge::SouthEast), pos: (419.0, 319.0), frame });
    let _ = step(&mut state, InteractionEvent::WindowRemoved { slot: 9 });
    assert!(state.is_active());
    let _ = step(&mut state, InteractionEvent::WindowRemoved { slot: 2 });
    assert_eq!(state, InteractionState::Idle);
}

#[test]
fn build_window_instances_translates_clips_and_preserves_layer_end_and_rounded_clip() {
    let rect = Instance {
        rect: [10.0, 20.0, 50.0, 40.0],
        radii: [0.0; 4],
        fill: [1.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let mut rounded = rect;
    rounded.clip = [5.0, 5.0, 40.0, 40.0];
    rounded.round_clip(4.0, ClipCurve::Circular);
    let layer_end = Instance::end_layer();

    let style = ChromeStyle {
        outer: [100.0, 50.0, 200.0, 128.0],
        content: [100.0, 50.0 + TITLEBAR_HEIGHT, 200.0, 100.0],
        scale: 2.0,
        titled: true,
        shadow: true,
        transparent: false,
        focused: true,
        dark: true,
        srgb_blend: true,
        close_hovered: false,
        close_pressed: false,
        clear_color: [0.1, 0.1, 0.1, 1.0],
    };
    let mut staged = Vec::new();
    build_window_instances(&[rect, rounded, layer_end], style, &mut staged);

    // Emits drop shadow, rounded frame/titlebar, 2× close segments, translated content, and border ring.
    assert!(staged.iter().any(|i| i.kind() == Some(crate::render::Kind::Shadow)));
    assert_eq!(staged.iter().filter(|i| i.kind() == Some(crate::render::Kind::Segment)).count(), 2);

    let translated = staged.iter().find(|i| i.fill == [1.0, 0.0, 0.0, 1.0] && i.fade == [0; 4]).expect("translated rect");
    let ox = 200.0;
    let oy = (50.0 + TITLEBAR_HEIGHT) * 2.0;
    assert_eq!(translated.rect, [ox + 10.0, oy + 20.0, 50.0, 40.0]);
    assert_eq!(translated.clip, [ox, oy, ox + 400.0, oy + 200.0]);

    let translated_round = staged.iter().find(|i| i.fill == [1.0, 0.0, 0.0, 1.0] && i.fade[3] != 0).expect("rounded clip rect");
    assert_eq!(translated_round.clip, [ox + 5.0, oy + 5.0, ox + 40.0, oy + 40.0]);

    let end = staged.iter().find(|i| i.kind() == Some(crate::render::Kind::LayerEnd)).expect("layer end preserved");
    assert_eq!(end.rect, layer_end.rect);
    assert_eq!(staged.last().expect("outer border").radii, [CORNER_RADIUS * 2.0; 4]);
}

#[test]
fn build_window_instances_skips_content_clip_clamp_for_spatial_instances() {
    let base = Instance {
        rect: [10.0, 20.0, 30.0, 40.0], radii: [0.0; 4], fill: [1.0; 4], border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0], uv: [0.0; 4], clip: [-20.0, 15.0, 500.0, 150.0], fade: [0; 4],
    };
    let sid1_closed = Instance { rect: [10.0, 1200.0, 30.0, 40.0], clip: [5.0, 1180.0, 80.0, 1260.0], ..base }.with_spatial_id(1);
    let sid1_open = Instance { clip: NO_CLIP, ..base }.with_spatial_id(1);
    let style = ChromeStyle {
        outer: [100.0, 50.0, 200.0, 100.0], content: [100.0, 50.0, 200.0, 100.0], scale: 2.0,
        titled: false, shadow: false, transparent: true, focused: true, dark: true,
        srgb_blend: true, close_hovered: false, close_pressed: false, clear_color: [0.0; 4],
    };
    assert_eq!(content_rect_px(style), [200.0, 100.0, 400.0, 200.0]);
    let mut staged = Vec::new();
    build_window_instances(&[base, sid1_closed, sid1_open], style, &mut staged);
    assert_eq!(staged.len(), 3);
    assert_eq!(staged[0].clip, [200.0, 115.0, 600.0, 250.0]);
    assert_eq!(staged[1].spatial_id(), 1);
    assert_eq!(staged[1].rect, [210.0, 1300.0, 30.0, 40.0]);
    assert_eq!(staged[1].clip, [205.0, 1280.0, 280.0, 1360.0]);
    assert_eq!(staged[2].spatial_id(), 1);
    assert_eq!(staged[2].clip, NO_CLIP);
}

#[test]
fn shift_window_spatial_nodes_shifts_and_clamps_active_clips_only() {
    let content_px = [100.0, 50.0, 200.0, 100.0];
    let mut out = vec![SpatialNode::IDENTITY];
    shift_window_spatial_nodes(&[], content_px, &mut out);
    assert!(out.is_empty() && out.capacity() >= 1);

    let box3 = [0.0, -10.0, 200.0, 90.0];
    let mut fade = pack_fade([0.0, 16.0, 0.0, 16.0], box3, box3);
    fade[3] = pack_clip_radii(box3, [6.0; 4]);
    let nodes = [
        SpatialNode::IDENTITY,
        SpatialNode { offset: [12.0, -400.0], opacity: 0.75, meta: SPATIAL_FLAG_HAS_OPACITY, clip: [-20.0, 10.0, 250.0, 80.0], fade: [0; 4] },
        SpatialNode { offset: [0.0, -30.0], clip: NO_CLIP, ..SpatialNode::IDENTITY },
        SpatialNode {
            offset: [4.0, -8.0], opacity: 0.5,
            meta: SPATIAL_FLAG_HAS_FADE | SPATIAL_FLAG_HAS_ROUND_CLIP | SPATIAL_FLAG_HAS_OPACITY | (1 << 8),
            clip: [NO_CLIP[0], -10.0, NO_CLIP[2], 90.0], fade,
        },
        SpatialNode { clip: [f32::NAN, 0.0, 50.0, 50.0], ..SpatialNode::IDENTITY },
    ];
    shift_window_spatial_nodes(&nodes, content_px, &mut out);
    assert_eq!(out[0], SpatialNode::IDENTITY);
    assert_eq!(out[1], SpatialNode { clip: [100.0, 60.0, 300.0, 130.0], ..nodes[1] });
    assert_eq!(out[2], SpatialNode { clip: [100.0, 50.0, 300.0, 150.0], ..nodes[2] });
    assert_eq!(out[3], SpatialNode { clip: [100.0, 40.0, 300.0, 140.0], ..nodes[3] });
    assert!(out[4].clip[0].is_nan());

    shift_window_spatial_nodes(&[SpatialNode::IDENTITY, nodes[2]], [0.0, 0.0, 200.0, 100.0], &mut out);
    assert_eq!(out[1].clip, [0.0, 0.0, 200.0, 100.0]);
    shift_window_spatial_nodes(&[SpatialNode::IDENTITY; MAX_SPATIAL_NODES + 4], content_px, &mut out);
    assert_eq!(out.len(), MAX_SPATIAL_NODES);
}

#[test]
fn composite_bgra_over_blends_transparent_opaque_and_translucent_pixels() {
    let mut dst = vec![10, 20, 30, 255, 100, 100, 100, 255, 0, 0, 200, 255];
    let src = vec![
        0, 0, 0, 0,         // transparent -> keep dst
        40, 50, 60, 255,    // opaque -> replace dst
        0, 128, 0, 128,     // ~50% premultiplied green over blue/red
    ];
    composite_bgra_over(&mut dst, (3, 1), &src, (3, 1), (0, 0));
    assert_eq!(&dst[0..4], &[10, 20, 30, 255]);
    assert_eq!(&dst[4..8], &[40, 50, 60, 255]);
    assert_eq!(dst[8], 0);
    assert_eq!(dst[9], 128);
    assert!((i16::from(dst[10]) - 100).abs() <= 1);
    assert_eq!(dst[11], 255);
}

#[test]
fn open_window_lifecycle_z_order_focus_routing_and_handle_placement() {
    let _ = crate::windows::take_opened();
    let (mut mgr, wakes) = test_manager((1000.0, 700.0), 2.0);
    let h1 = crate::open_window(
        plain_spec("first", (300.0, 200.0)).logical_position((40.0, 60.0)),
    );
    let h2 = crate::open_window(
        plain_spec("second", (300.0, 200.0)).logical_position((120.0, 100.0)),
    );

    let res = mgr.drain_all(None);
    assert!(res.changed);
    assert_eq!(mgr.visible_window_keys(), vec!["first", "second"]);
    assert_eq!(mgr.focused_key(), Some("second"));
    assert!(!mgr.primary_should_have_focus());

    let _ = mgr.step_all(0.0);
    let _ = mgr.mark_presented();
    assert!(h1.is_ready());
    assert_eq!(h1.scale(), Some(2.0));
    let pl = h1.placement().expect("in-canvas window reports placement");
    assert_eq!(pl.position, (80, 120));
    assert_eq!(pl.content_position, (80, (60 + TITLEBAR_HEIGHT as i32) * 2));
    assert_eq!(pl.content_size, (600, 400));
    assert_eq!(h1.outer_size(), Some((300.0, 200.0 + TITLEBAR_HEIGHT)));

    // Clicking exposed area of "first" raises and focuses it.
    let mut ctrl = false;
    let _ = mgr.pointer_move((50.0, 120.0));
    let click = mgr.mouse_button(PointerButton::Primary, true, Mods::default(), false, &mut ctrl);
    assert!(click.consumed);
    assert_eq!(mgr.visible_window_keys(), vec!["second", "first"]);
    assert_eq!(mgr.focused_key(), Some("first"));
    let _ = mgr.mouse_button(PointerButton::Primary, false, Mods::default(), false, &mut ctrl);

    // Clicking empty canvas restores focus to primary.
    let _ = mgr.pointer_move((900.0, 650.0));
    let outside = mgr.mouse_button(PointerButton::Primary, true, Mods::default(), false, &mut ctrl);
    assert!(!outside.consumed);
    assert!(outside.focus_changed);
    assert!(outside.primary_focused);
    assert_eq!(mgr.focused_key(), None);

    // WindowHandle::set_logical_position wakes host and updates placement.
    let before = wakes.load(Ordering::Relaxed);
    h2.set_logical_position((250.0, 180.0));
    assert!(wakes.load(Ordering::Relaxed) > before);
    let _ = mgr.drain_all(None);
    assert_eq!(h2.placement().expect("moved").position, (500, 360));

    // Closing via handle removes dynamic window and marks handle closed.
    h1.close();
    let _ = mgr.drain_all(None);
    assert!(h1.is_closed());
    assert_eq!(h1.placement(), None);
    assert_eq!(mgr.visible_window_keys(), vec!["second"]);
}

#[test]
fn duplicate_and_empty_window_keys_reject_and_close_handle_with_failure() {
    let _ = crate::windows::take_opened();
    let (mut mgr, _) = test_manager((800.0, 600.0), 1.0);
    let empty = crate::open_window(plain_spec("", (200.0, 150.0)));
    let main_dup = crate::open_window(plain_spec("main", (200.0, 150.0)));
    let a1 = crate::open_window(plain_spec("settings", (200.0, 150.0)));
    let a2 = crate::open_window(plain_spec("settings", (200.0, 150.0)));

    let _ = mgr.drain_all(None);
    assert!(empty.is_closed() && empty.failure().is_some());
    assert!(main_dup.is_closed() && main_dup.failure().is_some());
    assert!(!a1.is_closed() && a1.failure().is_none());
    assert!(a2.is_closed() && a2.failure().is_some());
}

#[test]
fn close_button_honors_on_close_request_defer_and_programmatic_close_bypasses() {
    let _ = crate::windows::take_opened();
    static ALLOW_CLOSE: AtomicBool = AtomicBool::new(false);
    static CLOSED: AtomicBool = AtomicBool::new(false);
    ALLOW_CLOSE.store(false, Ordering::SeqCst);
    CLOSED.store(false, Ordering::SeqCst);

    let app = App::new(AppSpec::new("Confirm", (260.0, 180.0), || (), |_, _| el()))
        .on_close_request(|_, _| {
            if ALLOW_CLOSE.load(Ordering::SeqCst) { CloseResponse::Close } else { CloseResponse::Defer }
        })
        .on_close(|_, _| {
            CLOSED.store(true, Ordering::SeqCst);
        });
    let h = crate::open_window(WindowSpec::from_app("confirm", app).logical_position((100.0, 100.0)));

    let (mut mgr, _) = test_manager((800.0, 600.0), 1.0);
    let _ = mgr.drain_all(None);
    let outer = mgr.window_frame("confirm").expect("frame");
    let cb = FrameMetrics { titled: true, resizable: true }.close_button_rect(outer).expect("close rect");
    let pt = (cb[0] + cb[2] * 0.5, cb[1] + cb[3] * 0.5);

    // First click deferred by on_close_request.
    let mut ctrl = false;
    let _ = mgr.pointer_move(pt);
    let _ = mgr.mouse_button(PointerButton::Primary, true, Mods::default(), false, &mut ctrl);
    let _ = mgr.mouse_button(PointerButton::Primary, false, Mods::default(), false, &mut ctrl);
    assert!(!h.is_closed());
    assert!(!CLOSED.load(Ordering::SeqCst));

    // Programmatic handle.close() bypasses on_close_request and fires on_close.
    h.close();
    let _ = mgr.drain_all(None);
    assert!(h.is_closed());
    assert!(CLOSED.load(Ordering::SeqCst));
}

#[test]
fn secondary_window_hides_on_close_and_reopens_with_retained_state() {
    let mut main_app = App::new(AppSpec::new("Main", (800.0, 600.0), || (), |_, _| el()));
    let sec_spec = WindowSpec::new(
        "inspector",
        AppSpec::new("Inspector", (240.0, 160.0), || 7u32, |_, _| el()),
    );
    let (sec_app_handle, sec_win_handle) = main_app.window(sec_spec);
    let raw = std::mem::take(&mut main_app.windows);

    let (mut mgr, _) = test_manager((800.0, 600.0), 1.0);
    for w in raw {
        mgr.open_spec(w);
    }
    sec_app_handle.update(|n, _| { *n = 42; });
    let _ = mgr.drain_all(None);
    assert_eq!(mgr.visible_window_keys(), vec!["inspector"]);

    sec_win_handle.close();
    let _ = mgr.drain_all(None);
    assert!(!sec_win_handle.is_closed(), "secondary window hides instead of permanently closing");
    assert!(mgr.visible_window_keys().is_empty());

    let seen = Arc::new(AtomicUsize::new(0));
    let seen_c = Arc::clone(&seen);
    sec_app_handle.update(move |n, _| { seen_c.store(*n as usize, Ordering::SeqCst); });
    sec_win_handle.open();
    let _ = mgr.drain_all(None);
    assert_eq!(mgr.visible_window_keys(), vec!["inspector"]);
    assert_eq!(seen.load(Ordering::SeqCst), 42);
}

#[test]
fn z_bands_order_always_on_top_and_overlays_above_normal_windows() {
    let _ = crate::windows::take_opened();
    let (mut mgr, _) = test_manager((800.0, 600.0), 1.0);
    let s_normal = mgr.open_spec(AnyWindowSpec::from(plain_spec("normal", (200.0, 150.0)))).expect("normal");
    let s_top = mgr
        .open_spec(AnyWindowSpec::from(
            plain_spec("pinned", (200.0, 150.0)).options(WindowOptions::default().always_on_top(true)),
        ))
        .expect("pinned");
    let (ov_pending, ov_handle) = PendingWebOverlay::new(
        OverlaySpec::new("hud", (160.0, 40.0), |_: &(), _| el())
            .options(OverlayOptions { level: OverlayLevel::AboveStatus, ..OverlayOptions::default() }),
        (),
        &WebOverlayDefaults::default(),
    );
    let s_ov = mgr.add_overlay(ov_pending);
    ov_handle.show();
    let _ = mgr.drain_all(None);

    // Even when raising the normal window via focus_window, pinned and overlay remain above it.
    let ord = crate::app::window_request_order();
    let _ = mgr.drain_all(Some((ord, "normal".into())));
    assert_eq!(mgr.focused_key(), Some("normal"));
    assert_eq!(mgr.z_order_slots(), &[s_normal, s_top, s_ov]);
}

#[test]
fn overlay_placement_input_regions_keys_and_outside_press() {
    struct OvState {
        avail: Option<Availability>,
        outside_clicks: usize,
        presented: usize,
        hidden: usize,
    }
    let mut spec = OverlaySpec::new("capsule", (200.0, 60.0), |_: &OvState, _| {
        el().size(200.0, 60.0).child(el().size(50.0, 60.0).hit())
    })
    .edge(ScreenEdge::Bottom)
    .margin(20.0)
    .align(Align::Center)
    .options(OverlayOptions {
        input: OverlayInput::Regions,
        keys: KeyPolicy::OnDemand,
        ..OverlayOptions::default()
    })
    .on_availability(|s, a, _| s.avail = Some(a));
    spec.on_outside_press = Some(|s, _, _| s.outside_clicks += 1);

    let (pending, handle) = PendingWebOverlay::new(
        spec,
        OvState { avail: None, outside_clicks: 0, presented: 0, hidden: 0 },
        &WebOverlayDefaults::default(),
    );
    let (mut mgr, _) = test_manager((800.0, 600.0), 1.0);
    let slot = mgr.add_overlay(pending);
    assert_eq!(handle.availability(), Availability::Available);
    assert!(!mgr.has_visible());

    handle.show();
    handle.after_presented(|s, _, _| s.presented += 1);
    let _ = mgr.drain_all(None);
    let _ = mgr.step_all(0.0);
    let _ = mgr.mark_presented();
    assert!(mgr.has_visible());

    // Bottom edge, margin 20, centered in 800x600 => x = 300, y = 520.
    // Hit region is only the left 50x60 strip (x in 300..350).
    assert_eq!(mgr.hit_test_top((320.0, 540.0)), Some((slot, HitRegion::Content)));
    assert_eq!(mgr.hit_test_top((420.0, 540.0)), None);

    // Pressing outside fires on_outside_press.
    let mut ctrl = false;
    let _ = mgr.pointer_move((10.0, 10.0));
    let _ = mgr.mouse_button(PointerButton::Primary, true, Mods::default(), false, &mut ctrl);

    // request_keys / release_keys toggle focus on KeyPolicy::OnDemand overlay.
    handle.request_keys();
    let _ = mgr.drain_all(None);
    assert_eq!(mgr.focused_slot(), Some(slot));
    handle.release_keys();
    let _ = mgr.drain_all(None);
    assert_eq!(mgr.focused_slot(), None);

    // AtPointer placement clamps inside canvas bounds.
    let _ = mgr.pointer_move((780.0, 590.0));
    handle.set_placement(Some(OverlayPlacement::AtPointer { offset: (10.0, 10.0) }));
    let _ = mgr.drain_all(None);
    assert!(mgr.hit_test_top((610.0, 550.0)).is_some());

    // Hide runs after_hidden and verify state counters.
    handle.after_hidden(|s, _| s.hidden += 1);
    handle.hide();
    let _ = mgr.drain_all(None);
    let snapshot = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)));
    let snap_c = Arc::clone(&snapshot);
    handle.update(move |s, _| {
        snap_c.0.store(s.outside_clicks, Ordering::SeqCst);
        snap_c.1.store(s.presented, Ordering::SeqCst);
        snap_c.2.store(s.hidden, Ordering::SeqCst);
    });
    let _ = mgr.drain_all(None);
    assert_eq!(snapshot.0.load(Ordering::SeqCst), 1);
    assert_eq!(snapshot.1.load(Ordering::SeqCst), 1);
    assert_eq!(snapshot.2.load(Ordering::SeqCst), 1);

    // Canvas resize repositions edge-anchored overlays and clamps titled windows.
    handle.set_placement(None);
    handle.show();
    let _ = mgr.drain_all(None);
    mgr.set_canvas_size((500.0, 400.0), 1.0);
    // Centered in 500x400 bottom margin 20 => x = 150, y = 320.
    assert_eq!(mgr.hit_test_top((170.0, 340.0)), Some((slot, HitRegion::Content)));
}

#[test]
fn cpu_painter_composites_in_canvas_window_over_primary_buffer() {
    let (mut mgr, _) = test_manager((160.0, 120.0), 1.0);
    let spec = WindowSpec::new(
        "card",
        AppSpec::new("Card", (60.0, 40.0), || (), |_, _| el().size(60.0, 40.0).fill(Color::WHITE)),
    )
    .options(WindowOptions::default().borderless(true))
    .logical_position((40.0, 30.0));
    let _ = mgr.open_spec(spec.into());
    let _ = mgr.drain_all(None);
    let _ = mgr.step_all(0.0);

    // Start with a solid dark-blue primary BGRA8 framebuffer.
    let mut dst = vec![0u8; 160 * 120 * 4];
    for px in dst.chunks_exact_mut(4) {
        px.copy_from_slice(&[180, 20, 10, 255]);
    }
    let mut painter = CpuPainter::new(1);
    let mut staged = Vec::new();
    mgr.for_each_visible_draw(true, |_, mut style, rt| {
        let bounds = padded_shadow_bounds_px(style.outer, style.shadow, style.focused, style.scale, (160, 120))
            .expect("bounds");
        let (bw, bh) = (bounds[2] - bounds[0], bounds[3] - bounds[1]);
        style.outer[0] -= bounds[0] as f32;
        style.outer[1] -= bounds[1] as f32;
        style.content[0] -= bounds[0] as f32;
        style.content[1] -= bounds[1] as f32;
        painter.fill_masks(&mut rt.text.atlas);
        build_window_instances(&rt.instances, style, &mut staged);
        let mut src = vec![0u8; bw as usize * bh as usize * 4];
        let scene = Scene::new(&staged, &rt.text.atlas, &rt.images, (bw, bh), [0.0; 4]).lcd(false);
        painter.paint(&scene, &mut Target::new(&mut src, bw, bh)).expect("cpu paint succeeds");
        composite_bgra_over(&mut dst, (160, 120), &src, (bw, bh), (bounds[0], bounds[1]));
    });

    // Outside the window stays primary dark-blue; inside the window is white.
    let bg_off = (5 * 160 + 5) * 4;
    assert_eq!(&dst[bg_off..bg_off + 4], &[180, 20, 10, 255]);
    let fg_off = (50 * 160 + 70) * 4;
    assert_eq!(&dst[fg_off..fg_off + 4], &[255, 255, 255, 255]);
}

#[test]
fn in_canvas_secondary_window_fires_on_active_trim_and_on_rest_across_lifecycle() {
    use std::time::Duration;
    use crate::window::{RestEffect, RestEvent, rest};

    struct Counts {
        trims: Arc<AtomicUsize>,
        rests: Arc<AtomicUsize>,
        dirty_on_trim: bool,
        dirty_on_rest: bool,
        arm_wake_on_trim: bool,
    }

    let trims = Arc::new(AtomicUsize::new(0));
    let rests = Arc::new(AtomicUsize::new(0));
    let trims_c = Arc::clone(&trims);
    let rests_c = Arc::clone(&rests);

    let mut main_app = App::new(AppSpec::new("Main", (800.0, 600.0), || (), |_, _| el()));
    let sec_app = AppSpec::without_init(
        "Inspector",
        (300.0, 200.0),
        |_: &Counts, _| el().w_full().h_full().fill(Color::WHITE),
    )
    .with_state(Counts {
        trims: Arc::clone(&trims_c),
        rests: Arc::clone(&rests_c),
        dirty_on_trim: false,
        dirty_on_rest: true,
        arm_wake_on_trim: true,
    })
    .on_active_trim(|s, tx| {
        s.trims.fetch_add(1, Ordering::SeqCst);
        if s.arm_wake_on_trim {
            tx.wake_after(Duration::from_secs(5));
        }
        s.dirty_on_trim
    })
    .on_rest(|s, _| {
        s.rests.fetch_add(1, Ordering::SeqCst);
        s.dirty_on_rest
    });
    let sec_spec = WindowSpec::from_app("inspector", sec_app);
    let (_sec_app_handle, sec_win_handle) = main_app.window(sec_spec);
    let raw = std::mem::take(&mut main_app.windows);

    let (mut mgr, _) = test_manager((800.0, 600.0), 1.0);
    let slot = mgr
        .open_spec(raw.into_iter().next().expect("secondary window spec"))
        .expect("in-canvas window opened");
    let _ = mgr.drain_all(None);
    let _ = mgr.step_all(0.0);

    // Mount a visible overlay alongside to verify overlays do not interfere with WindowSpec rest.
    let ov_spec = OverlaySpec::new("hud", (100.0, 40.0), |_: &(), _| el().size(100.0, 40.0));
    let (ov_pending, ov_handle) = PendingWebOverlay::new(ov_spec, (), &WebOverlayDefaults::default());
    let _ = mgr.add_overlay(ov_pending);
    ov_handle.show();
    let _ = mgr.drain_all(None);

    let t0 = crate::time::now();
    // Started child windows and overlays must automatically share the manager's single wall_start.
    let shared_origin = mgr.wall_start();
    mgr.for_each_rt_mut(|rt| assert_eq!(rt.wall_start, Some(shared_origin)));
    assert!(mgr.step_rest_windows(RestEvent::Drew { now: t0, low: false }).actions.is_empty());
    assert_eq!(mgr.rest_wake_deadline(false, true, t0), Some(t0 + rest::REST_AFTER));
    assert!(mgr.rest_wake_deadline(true, false, t0).is_none());

    // Off-grid draw stays exact once settled idle while active unpaced drawing quantizes to +3 s.
    let t_off = t0 + Duration::from_millis(8);
    assert!(mgr.step_rest_windows(RestEvent::Drew { now: t_off, low: false }).actions.is_empty());
    assert_eq!(mgr.rest_wake_deadline(false, true, t_off), Some(t_off + rest::REST_AFTER));
    assert_eq!(mgr.rest_wake_deadline(false, false, t_off), Some(t0 + Duration::from_secs(3)));

    // Continuous drawing every 1 s for 35 s fires on_active_trim once at 30 s and never on_rest.
    let mut active_trim_secs = Vec::new();
    for sec in 1..=35 {
        let now = t0 + Duration::from_secs(sec);
        let woke = mgr.step_rest_windows(RestEvent::Woke { now });
        if !woke.actions.is_empty() {
            assert_eq!(woke.actions.len(), 1);
            assert_eq!(woke.actions[0].slot, slot);
            assert_eq!(woke.actions[0].effect, RestEffect::TrimUnused);
            assert!(!woke.needs_redraw, "on_active_trim returned false");
            assert!(
                mgr.earliest_wake_deadline().is_some(),
                "tx.wake_after queued by on_active_trim returning false must be reflected immediately"
            );
            active_trim_secs.push(sec);
        }
        assert!(mgr.step_rest_windows(RestEvent::Drew { now, low: false }).actions.is_empty());
    }
    assert_eq!(active_trim_secs, vec![30]);
    assert_eq!(trims.load(Ordering::SeqCst), 1);
    assert_eq!(rests.load(Ordering::SeqCst), 0);

    // Stopping draws for REST_AFTER (2 s) fires on_rest (GiveBackUnused) and propagates needs_redraw.
    let idle_at = t0 + Duration::from_secs(35) + rest::REST_AFTER;
    let idle = mgr.step_rest_windows(RestEvent::Woke { now: idle_at });
    assert_eq!(idle.actions.len(), 1);
    assert_eq!(idle.actions[0].slot, slot);
    assert_eq!(idle.actions[0].effect, RestEffect::GiveBackUnused);
    assert!(idle.needs_redraw, "on_rest returning true must request redraw");
    assert_eq!(rests.load(Ordering::SeqCst), 1);
    assert_eq!(mgr.rest_wake_deadline(false, true, idle_at), None);

    // Host canvas going unseen (Occluded(true) / document.hidden) fires GiveBackAll once and is idempotent.
    let unseen = mgr.step_rest_windows(RestEvent::Unseen);
    assert_eq!(unseen.actions.len(), 1);
    assert_eq!(unseen.actions[0].effect, RestEffect::GiveBackAll);
    assert!(unseen.dirty_unseen);
    assert_eq!(rests.load(Ordering::SeqCst), 2);
    assert!(mgr.step_rest_windows(RestEvent::Unseen).actions.is_empty());
    assert_eq!(rests.load(Ordering::SeqCst), 2);

    // Covered background-tab trim sweeps started in-canvas windows via on_active_trim without rAF,
    // and covered_wake_due advances any expired child timer and refreshes earliest_wake_deadline.
    assert!(!mgr.trim_unused_covered());
    assert_eq!(trims.load(Ordering::SeqCst), 2);
    assert!(mgr.earliest_wake_deadline().is_some());
    assert!(!mgr.any_covered_timer_due(t0));
    // Advance the shared wall-clock origin past the 5 s child wake so both the due check and
    // `RuntimeCore::covered_wake` (which reads `wall_start.elapsed()`) see the timer due.
    let after_child_due = crate::time::now();
    mgr.set_wall_start(after_child_due - Duration::from_secs(10));
    assert!(mgr.any_covered_timer_due(after_child_due));
    let (_, next_deadline) = mgr.covered_wake_due(after_child_due);
    assert_eq!(next_deadline, None, "due child timer must clear after covered_wake_due");

    // Drawing again and then hiding the secondary window via WindowHandle::hide fires on_rest (Unseen)
    // and records the slot for GPU/CPU cache give-back.
    let t2 = idle_at + Duration::from_secs(5);
    assert!(mgr.step_rest_windows(RestEvent::Drew { now: t2, low: false }).actions.is_empty());
    sec_win_handle.hide();
    let _ = mgr.drain_all(None);
    assert_eq!(rests.load(Ordering::SeqCst), 3);
    assert_eq!(mgr.take_hidden_slots(), vec![slot]);
}

#[test]
fn in_canvas_bounds_and_composite_guard_sub_unit_max_extreme_aspect_and_overflow() {
    // Sub-unit max normalizes to >= 1.0 so aspect clamping never panics with min > max.
    assert_eq!(
        clamp_content_size((100.0, 100.0), (1.0, 1.0), Some((0.5, 0.25)), Some((2.0, 1.0))),
        (1.0, 1.0)
    );

    // Extreme aspect ratios that overflow f32 division stay finite and >= min in f64 math.
    let wide = clamp_content_size((100.0, 100.0), (10.0, 10.0), None, Some((f32::MAX, f32::from_bits(1))));
    assert!(wide.0.is_finite() && wide.1.is_finite() && wide.0 >= 10.0 && wide.1 >= 10.0);
    let tall = clamp_content_size((100.0, 100.0), (10.0, 10.0), None, Some((f32::from_bits(1), f32::MAX)));
    assert!(tall.0.is_finite() && tall.1.is_finite() && tall.0 >= 10.0 && tall.1 >= 10.0);
    let bounded = clamp_content_size((f32::MAX, f32::MAX), (10.0, 10.0), Some((500.0, 400.0)), Some((16.0, 9.0)));
    assert!(bounded.0.is_finite() && bounded.1.is_finite());
    assert!(bounded.0 >= 10.0 && bounded.0 <= 500.0 && bounded.1 >= 10.0 && bounded.1 <= 400.0);

    // center_origin sanitizes non-finite canvas and outer_size inputs.
    assert_eq!(center_origin((f32::NAN, f32::NEG_INFINITY), (800.0, 600.0)), (399.5, 299.5));
    assert_eq!(center_origin((200.0, 100.0), (f32::INFINITY, f32::NAN)), (0.0, 0.0));

    // composite_bgra_over exits cleanly without overflowing stride/size arithmetic or panicking.
    let mut dst = vec![1, 2, 3, 255];
    let src = vec![9, 8, 7, 255];
    composite_bgra_over(&mut dst, (u32::MAX, u32::MAX), &src, (1, 1), (0, 0));
    assert_eq!(dst, vec![1, 2, 3, 255]);
    composite_bgra_over(&mut dst, (1, 1), &src, (u32::MAX, u32::MAX), (0, 0));
    assert_eq!(dst, vec![1, 2, 3, 255]);
    composite_bgra_over(&mut dst, (2, 2), &src, (1, 1), (0, 0));
    assert_eq!(dst, vec![1, 2, 3, 255]);
}

#[test]
fn in_canvas_placement_and_overlay_coords_ignore_non_finite_and_f32_overflow() {
    let mut main_app = App::new(AppSpec::new("Main", (800.0, 600.0), || (), |_, _| el()));
    let spec = plain_spec("pos", (200.0, 150.0)).logical_position((1e308, f64::NAN));
    let (_app_h, win_h) = main_app.window(spec);
    let raw = std::mem::take(&mut main_app.windows);
    let (mut mgr, _) = test_manager((800.0, 600.0), 1.0);
    for w in raw {
        mgr.open_spec(w);
    }
    let _ = mgr.drain_all(None);
    let initial = mgr.window_frame("pos").expect("frame");
    assert!(initial.iter().all(|v| v.is_finite()));

    win_h.set_logical_position((1e308, 10.0));
    win_h.set_logical_position((f64::NAN, 10.0));
    win_h.set_outer_frame((1e308, 20.0), (260.0, 180.0));
    let _ = mgr.drain_all(None);
    assert_eq!(mgr.window_frame("pos"), Some(initial));

    win_h.place(
        DisplayTarget::Primary,
        OverlayPlacement::Rect { x: f32::NAN, y: f32::INFINITY, width: 220.0, height: 140.0 },
    );
    let _ = mgr.drain_all(None);
    let placed = mgr.window_frame("pos").expect("placed");
    assert_eq!((placed[0], placed[1]), (0.0, 0.0));
    assert!(placed.iter().all(|v| v.is_finite()));

    let ov_spec = OverlaySpec::new("bad-coords", (120.0, 40.0), |_: &(), _| el())
        .edge(ScreenEdge::Top)
        .margin(f32::NAN)
        .align(Align::Start)
        .inset(f32::INFINITY)
        .options(OverlayOptions { input: OverlayInput::All, ..OverlayOptions::default() });
    let (pending, ov_h) = PendingWebOverlay::new(ov_spec, (), &WebOverlayDefaults::default());
    let slot = mgr.add_overlay(pending);
    ov_h.show();
    let _ = mgr.drain_all(None);
    assert_eq!(mgr.hit_test_top((10.0, 10.0)), Some((slot, HitRegion::Content)));

    ov_h.place(ScreenEdge::Top, f32::INFINITY);
    ov_h.set_align(Align::Start, f32::NEG_INFINITY);
    let _ = mgr.drain_all(None);
    assert_eq!(mgr.hit_test_top((10.0, 10.0)), Some((slot, HitRegion::Content)));

    ov_h.set_placement(Some(OverlayPlacement::Rect {
        x: f32::NAN,
        y: f32::INFINITY,
        width: 120.0,
        height: 40.0,
    }));
    let _ = mgr.drain_all(None);
    assert_eq!(mgr.hit_test_top((10.0, 10.0)), Some((slot, HitRegion::Content)));
}

#[test]
fn in_canvas_overlay_and_window_callbacks_resolve_on_present_hide_and_close() {
    let (mut mgr, wakes) = test_manager((800.0, 600.0), 1.0);
    let presented = Arc::new(AtomicUsize::new(0));
    let discarded = Arc::new(AtomicUsize::new(0));
    let committed = Arc::new(AtomicUsize::new(0));
    let not_committed = Arc::new(AtomicUsize::new(0));
    let closed_captures = Arc::new(AtomicUsize::new(0));

    let (pending, ov_h) = PendingWebOverlay::new(
        OverlaySpec::new("cb", (120.0, 40.0), |_: &(), _| el()),
        (),
        &WebOverlayDefaults::default(),
    );
    let _ = mgr.add_overlay(pending);

    // Hidden after_committed resolves immediately as NotCommitted without marking changed.
    let nc = Arc::clone(&not_committed);
    ov_h.after_committed(move |_, o, _| {
        if o == CommittedOutcome::NotCommitted {
            nc.fetch_add(1, Ordering::SeqCst);
        }
    });
    assert!(!mgr.drain_all(None).changed);
    assert_eq!(not_committed.load(Ordering::SeqCst), 1);

    // Showing and presenting delivers handle + runtime callbacks and wakes the host.
    let c = Arc::clone(&committed);
    let p1 = Arc::clone(&presented);
    let p2 = Arc::clone(&presented);
    ov_h.show();
    ov_h.after_committed(move |_, o, _| {
        if o == CommittedOutcome::Committed {
            c.fetch_add(1, Ordering::SeqCst);
        }
    });
    ov_h.after_presented(move |_, o, _| {
        if matches!(o, PresentedOutcome::Presented(None)) {
            p1.fetch_add(1, Ordering::SeqCst);
        }
    });
    ov_h.update(move |_, tx| {
        tx.after_presented::<()>(move |_, o, _| {
            if matches!(o, PresentedOutcome::Presented(None)) {
                p2.fetch_add(1, Ordering::SeqCst);
            }
        });
    });
    assert!(mgr.drain_all(None).changed);
    let _ = mgr.step_all(0.0);
    let wb = wakes.load(Ordering::Relaxed);
    let _ = mgr.mark_presented();
    assert!(wakes.load(Ordering::Relaxed) > wb);
    let _ = mgr.step_all(0.0);
    assert_eq!(committed.load(Ordering::SeqCst), 1);
    assert_eq!(presented.load(Ordering::SeqCst), 2);

    // Queuing after_committed while already visible marks drain changed, and hide cancels all pending.
    let nc = Arc::clone(&not_committed);
    ov_h.after_committed(move |_, o, _| {
        if o == CommittedOutcome::NotCommitted {
            nc.fetch_add(1, Ordering::SeqCst);
        }
    });
    assert!(mgr.drain_all(None).changed);
    let d1 = Arc::clone(&discarded);
    let d2 = Arc::clone(&discarded);
    ov_h.after_presented(move |_, o, _| {
        if matches!(o, PresentedOutcome::Discarded) {
            d1.fetch_add(1, Ordering::SeqCst);
        }
    });
    ov_h.update(move |_, tx| {
        tx.after_presented::<()>(move |_, o, _| {
            if matches!(o, PresentedOutcome::Discarded) {
                d2.fetch_add(1, Ordering::SeqCst);
            }
        });
    });
    let _ = mgr.drain_all(None);
    ov_h.hide();
    let _ = mgr.drain_all(None);
    assert_eq!(not_committed.load(Ordering::SeqCst), 2);
    assert_eq!(discarded.load(Ordering::SeqCst), 2);

    // Closing an overlay resolves queued handle callbacks and cancels runtime presented + captures.
    let d3 = Arc::clone(&discarded);
    let d4 = Arc::clone(&discarded);
    let nc = Arc::clone(&not_committed);
    let cc = Arc::clone(&closed_captures);
    ov_h.show();
    ov_h.update(move |_, tx| {
        tx.after_presented::<()>(move |_, o, _| {
            if matches!(o, PresentedOutcome::Discarded) {
                d3.fetch_add(1, Ordering::SeqCst);
            }
        });
        tx.capture_frame::<()>(move |_, res, _| {
            if matches!(res, Err(CaptureError::WindowClosed)) {
                cc.fetch_add(1, Ordering::SeqCst);
            }
        });
    });
    let _ = mgr.drain_all(None);
    ov_h.after_presented(move |_, o, _| {
        if matches!(o, PresentedOutcome::Discarded) {
            d4.fetch_add(1, Ordering::SeqCst);
        }
    });
    ov_h.after_committed(move |_, o, _| {
        if o == CommittedOutcome::NotCommitted {
            nc.fetch_add(1, Ordering::SeqCst);
        }
    });
    ov_h.close();
    let _ = mgr.drain_all(None);
    assert_eq!(discarded.load(Ordering::SeqCst), 4);
    assert_eq!(not_committed.load(Ordering::SeqCst), 3);
    assert_eq!(closed_captures.load(Ordering::SeqCst), 1);

    // Window answers after_presented on subsequent presents with wake, cancels on hide, and cancels on close.
    let mut main_app = App::new(AppSpec::new("Main", (800.0, 600.0), || (), |_, _| el()));
    let (win_app, win_h) = main_app.window(plain_spec("w", (240.0, 160.0)));
    for w in std::mem::take(&mut main_app.windows) {
        mgr.open_spec(w);
    }
    let _ = mgr.drain_all(None);
    let _ = mgr.step_all(0.0);
    let _ = mgr.mark_presented();

    let p3 = Arc::clone(&presented);
    win_app.update(move |_, tx| {
        tx.after_presented::<()>(move |_, o, _| {
            if matches!(o, PresentedOutcome::Presented(None)) {
                p3.fetch_add(1, Ordering::SeqCst);
            }
        });
    });
    let _ = mgr.drain_all(None);
    let wb = wakes.load(Ordering::Relaxed);
    let _ = mgr.mark_presented();
    assert!(wakes.load(Ordering::Relaxed) > wb);
    let _ = mgr.step_all(0.0);
    assert_eq!(presented.load(Ordering::SeqCst), 3);

    let d5 = Arc::clone(&discarded);
    win_app.update(move |_, tx| {
        tx.after_presented::<()>(move |_, o, _| {
            if matches!(o, PresentedOutcome::Discarded) {
                d5.fetch_add(1, Ordering::SeqCst);
            }
        });
    });
    let _ = mgr.drain_all(None);
    win_h.hide();
    let _ = mgr.drain_all(None);
    assert_eq!(discarded.load(Ordering::SeqCst), 5);

    let d6 = Arc::clone(&discarded);
    let cc2 = Arc::clone(&closed_captures);
    win_h.open();
    win_app.update(move |_, tx| {
        tx.after_presented::<()>(move |_, o, _| {
            if matches!(o, PresentedOutcome::Discarded) {
                d6.fetch_add(1, Ordering::SeqCst);
            }
        });
        tx.capture_frame::<()>(move |_, res, _| {
            if matches!(res, Err(CaptureError::WindowClosed)) {
                cc2.fetch_add(1, Ordering::SeqCst);
            }
        });
    });
    let _ = mgr.drain_all(None);
    mgr.shutdown();
    assert_eq!(discarded.load(Ordering::SeqCst), 6);
    assert_eq!(closed_captures.load(Ordering::SeqCst), 2);
}
