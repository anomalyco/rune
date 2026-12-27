//! Deterministic cross-platform unit tests for [`NativeView`], [`El::native_view`],
//! [`NativeViewDraw`], clipping, lifecycle, modals, `El::inert`, Tab order, `El::cache()`,
//! drag-preview isolation, `Presented` diffing, and struct size invariants.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::collections::HashSet;
use std::mem::size_of;

use crate::memo::memo;
use crate::system_material::{PresentFlag, STATIC_SETTLE_FRAMES, material_sync_flag};
use crate::{Color, Cx, El, Env, Key, KeyEvent, Mods, NativeView, Runtime, ScrollSpec, Tx, col, el};

use super::{AppliedState, clip_and_inner_frames, dedup_last_indices, shown_matches_draws};

fn test_env(scale: f32) -> Env {
    Env::new(true, scale)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
}

fn shift_tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.0);
}

#[test]
fn size_and_cold_allocation_invariants_hold() {
    assert_eq!(size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes, got {}", size_of::<Tx>());

    let plain = el().size(10.0, 10.0);
    assert!(plain.cold.is_empty(), "plain el() must not allocate ElCold");
}

#[test]
fn handle_clone_identity_equality_hash_and_support() {
    let a = NativeView::new();
    let a_clone = a.clone();
    let b = NativeView::default();

    assert_eq!(a, a_clone);
    assert_eq!(a.id(), a_clone.id());
    assert_ne!(a.id().get(), 0);
    assert_ne!(a, b);
    assert_ne!(a.id(), b.id());

    #[allow(clippy::mutable_key_type)]
    let mut set = HashSet::new();
    assert!(set.insert(a.clone()));
    assert!(!set.insert(a_clone));
    assert!(set.insert(b));
    assert_eq!(set.len(), 2);

    let dbg = format!("{a:?}");
    assert!(dbg.contains("NativeView"));
    assert_eq!(
        NativeView::is_supported(),
        cfg!(all(
            feature = "desktop-shell",
            any(
                target_os = "macos",
                target_os = "ios",
                target_os = "windows",
                target_arch = "wasm32",
                all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            )
        ))
    );
    assert!(!a.in_window());
    assert!(!a.has_subviews());
    assert!(!a.is_occupied());
    a.set_occupied(true);
    assert!(a.is_occupied());
    assert!(a.has_subviews());
    a.set_occupied(false);
    assert!(!a.is_occupied());
    assert!(!a.has_subviews());
    let shared = a.clone();
    assert!(!a.passes_scroll());
    a.set_passes_scroll(true);
    assert!(a.passes_scroll());
    assert!(shared.passes_scroll());
    shared.set_passes_scroll(false);
    assert!(!a.passes_scroll());
}

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows", target_arch = "wasm32", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
#[test]
fn unsupported_platform_stub_returns_unavailable_window_handle() {
    use winit::raw_window_handle::{HandleError, HasDisplayHandle, HasWindowHandle};
    let slot = NativeView::new();
    assert!(!slot.is_backed());
    assert!(!slot.in_window());
    assert!(!slot.has_subviews());
    assert!(matches!(slot.window_handle(), Err(HandleError::Unavailable)));
    assert!(matches!(slot.display_handle(), Err(HandleError::Unavailable)));
}

#[test]
fn clip_and_inner_frames_preserves_full_unclipped_size_when_scrolled() {
    // Unclipped: clip matches full rect, inner sits at (0, 0).
    let (clip_f, inner_f) = clip_and_inner_frames([20.0, 30.0, 200.0, 120.0], None);
    assert_eq!(clip_f, [20.0, 30.0, 200.0, 120.0]);
    assert_eq!(inner_f, [0.0, 0.0, 200.0, 120.0]);

    // Top-clipped by 25pt scroll: outer shrinks to visible 95pt, inner shifts up -25pt keeping full 120pt height.
    let (clip_f, inner_f) =
        clip_and_inner_frames([10.0, -25.0, 200.0, 120.0], Some([10.0, 0.0, 200.0, 95.0]));
    assert_eq!(clip_f, [10.0, 0.0, 200.0, 95.0]);
    assert_eq!(inner_f, [0.0, -25.0, 200.0, 120.0]);

    // 2D clipped (left by 15pt, top by 10pt, bottom by 20pt).
    let (clip_f, inner_f) =
        clip_and_inner_frames([5.0, 10.0, 100.0, 80.0], Some([20.0, 20.0, 85.0, 50.0]));
    assert_eq!(clip_f, [20.0, 20.0, 85.0, 50.0]);
    assert_eq!(inner_f, [-15.0, -10.0, 100.0, 80.0]);
}

#[test]
fn placement_reports_physical_pixels_and_points_helper_converts_by_scale() {
    let slot = NativeView::new();
    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| {
            el().size(300.0, 200.0).child(
                el().key("host")
                    .absolute(12.0, 24.0)
                    .size(160.0, 80.0)
                    .radius(14.0)
                    .continuous_corners()
                    .opacity(0.75)
                    .native_view(s),
            )
        },
        (300.0, 200.0),
        test_env(2.0),
    );
    rt.frame(0.0);

    assert_eq!(rt.native_views().len(), 1);
    let draw = &rt.native_views()[0];
    assert_eq!(draw.view_id, slot.id());
    assert_eq!(draw.rect, [24.0, 48.0, 320.0, 160.0]);
    assert_eq!(draw.clip, None);
    assert_eq!(draw.radius, 28.0);
    assert!(draw.continuous);
    assert!((draw.opacity - 0.75).abs() < 1e-5);
    assert!(!draw.inert);

    let (rect_pt, clip_pt, radius_pt) = draw.points(rt.window_scale());
    assert_eq!(rect_pt, [12.0, 24.0, 160.0, 80.0]);
    assert_eq!(clip_pt, None);
    assert_eq!(radius_pt, 14.0);

    // Zero / negative scale is safely clamped without NaN or Inf.
    let (clamped, _, r_clamped) = draw.points(0.0);
    assert!(clamped.iter().all(|v| v.is_finite()));
    assert!(r_clamped.is_finite());

    // A native_view leaf counts as visible content, not a blank hit zone.
    assert!(!rt.core().tree.blank_leaves().iter().any(|p| p.contains("host")));
}

#[test]
fn scroll_viewport_clips_and_culls_native_views_every_frame() {
    struct State {
        a: NativeView,
        b: NativeView,
        c: NativeView,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 100.0).scroll(ScrollSpec::default()).child(
            col().w_full()
                .child(el().key("top").size(80.0, 60.0).native_view(&s.a))
                .child(el().key("mid").size(80.0, 60.0).native_view(&s.b))
                .child(el().key("bot").size(80.0, 60.0).native_view(&s.c)),
        )
    }

    let state = State { a: NativeView::new(), b: NativeView::new(), c: NativeView::new() };
    let (id_a, id_b, id_c) = (state.a.id(), state.b.id(), state.c.id());
    let mut rt = Runtime::new(state, view, (200.0, 100.0), test_env(2.0));
    rt.frame(0.0);

    // At scroll=0 (2x scale): top [0..120] unclipped, mid [120..240] clipped to [120..200], bot culled.
    assert_eq!(rt.native_views().len(), 2);
    assert_eq!(rt.native_views()[0].view_id, id_a);
    assert_eq!(rt.native_views()[0].rect, [0.0, 0.0, 160.0, 120.0]);
    assert_eq!(rt.native_views()[0].clip, None);
    let mid_node = rt.native_views()[1].id;
    assert_eq!(rt.native_views()[1].view_id, id_b);
    assert_eq!(rt.native_views()[1].rect, [0.0, 120.0, 160.0, 120.0]);
    assert_eq!(rt.native_views()[1].clip, Some([0.0, 120.0, 160.0, 80.0]));

    // Scroll down 70pt: top culled, mid [-10..50]pt clipped to [0..50]pt, bot [50..110]pt clipped to [50..100]pt.
    rt.wheel(50.0, 50.0, -70.0);
    rt.frame(0.016);
    assert_eq!(rt.native_views().len(), 2);
    assert_eq!(rt.native_views()[0].id, mid_node, "NodeId must stay stable across scroll frames");
    assert_eq!(rt.native_views()[0].view_id, id_b);
    assert_eq!(
        rt.native_views()[0].points(2.0),
        ([0.0, -10.0, 80.0, 60.0], Some([0.0, 0.0, 80.0, 50.0]), 0.0)
    );
    assert_eq!(rt.native_views()[1].view_id, id_c);
    assert_eq!(
        rt.native_views()[1].points(2.0),
        ([0.0, 50.0, 80.0, 60.0], Some([0.0, 50.0, 80.0, 50.0]), 0.0)
    );
}

#[test]
fn ancestor_clip_window_bounds_collapse_and_unmount_hide_view() {
    struct State {
        slot: NativeView,
        shown: bool,
        w: f32,
        h: f32,
        opacity: f32,
        x: f32,
        clip_w: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().size(200.0, 150.0).instant_changes();
        if s.shown {
            root = root.child(
                el().key("clip")
                    .absolute(0.0, 0.0)
                    .size(s.clip_w, 150.0)
                    .clip_soft(0.0)
                    .child(
                        el().key("host")
                            .absolute(s.x, 10.0)
                            .size(s.w, s.h)
                            .opacity(s.opacity)
                            .native_view(&s.slot),
                    ),
            );
        }
        root
    }

    let slot = NativeView::new();
    let mut rt = Runtime::new(
        State { slot: slot.clone(), shown: true, w: 100.0, h: 50.0, opacity: 1.0, x: 50.0, clip_w: 100.0 },
        view,
        (200.0, 150.0),
        test_env(1.0),
    );
    rt.frame(0.0);
    // Clipped horizontally by ancestor [0..100].
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].rect, [50.0, 10.0, 100.0, 50.0]);
    assert_eq!(rt.native_views()[0].clip, Some([50.0, 10.0, 50.0, 50.0]));

    // Widen ancestor beyond window, push host across window right edge [0..200].
    rt.state.clip_w = 400.0;
    rt.state.x = 160.0;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].clip, Some([160.0, 10.0, 40.0, 50.0]));

    // Completely outside window -> culled.
    rt.state.x = 220.0;
    rt.invalidate();
    rt.frame(0.032);
    assert!(rt.native_views().is_empty());

    // Collapsed zero height -> culled.
    rt.state.x = 10.0;
    rt.state.h = 0.0;
    rt.invalidate();
    rt.frame(0.048);
    assert!(rt.native_views().is_empty());

    // Zero opacity -> culled.
    rt.state.h = 50.0;
    rt.state.opacity = 0.0;
    rt.invalidate();
    rt.frame(0.064);
    assert!(rt.native_views().is_empty());

    // Visible again -> restored.
    rt.state.opacity = 1.0;
    rt.invalidate();
    rt.frame(0.080);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].view_id, slot.id());

    // Unmount element -> omitted, and slot drops cleanly to app-held clone count.
    rt.state.shown = false;
    rt.invalidate();
    rt.frame(0.096);
    assert!(rt.native_views().is_empty());
    assert_eq!(slot.strong_count(), 2, "only `slot` and `rt.state.slot` should remain strong");
}

#[test]
fn modal_hides_covered_host_while_inert_keeps_host_visible_and_noninteractive() {
    struct State {
        bg: NativeView,
        modal_view: NativeView,
        inert: bool,
        modal_open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let bg_host = el().key("bg").absolute(0.0, 0.0).size(100.0, 60.0).native_view(&s.bg);
        let bg_wrap = if s.inert { el().size(200.0, 200.0).inert().child(bg_host) } else { el().size(200.0, 200.0).child(bg_host) };
        let mut root = el().size(200.0, 200.0).child(bg_wrap);
        if s.modal_open {
            root = root.child(
                el().key("dialog")
                    .absolute(20.0, 20.0)
                    .size(160.0, 120.0)
                    .modal(true, |_: &mut State| {})
                    .child(el().key("inside").size(80.0, 40.0).native_view(&s.modal_view)),
            );
        }
        root
    }

    let bg = NativeView::new();
    let modal_view = NativeView::new();
    let mut rt = Runtime::new(
        State { bg: bg.clone(), modal_view: modal_view.clone(), inert: false, modal_open: false },
        view,
        (200.0, 200.0),
        test_env(1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].view_id, bg.id());
    assert!(!rt.native_views()[0].inert);

    // Inside El::inert without a modal: remains visible with `inert == true`.
    rt.state.inert = true;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].view_id, bg.id());
    assert!(rt.native_views()[0].inert);

    // Behind an active modal: background host is hidden (omitted); host inside the modal stays visible.
    rt.state.inert = false;
    rt.state.modal_open = true;
    rt.invalidate();
    rt.frame(0.032);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].view_id, modal_view.id());
    assert!(!rt.native_views()[0].inert);

    // Closing modal restores background host.
    rt.state.modal_open = false;
    rt.invalidate();
    rt.frame(0.048);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].view_id, bg.id());
}

#[test]
fn tab_order_includes_occupied_host_and_skips_empty_inert_modal_disabled_and_negative() {
    struct State {
        slot: NativeView,
        inert: bool,
        disabled: bool,
        opt_out: bool,
        neg_tab: bool,
        modal_open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut host = el().key("host").size(80.0, 24.0).native_view(&s.slot);
        if s.disabled {
            host = host.disabled(true);
        }
        if s.opt_out {
            host = host.focusable(false);
        }
        if s.neg_tab {
            host = host.tab_index(-1);
        }
        if s.inert {
            host = el().inert().child(host);
        }
        let mut root = col().size(240.0, 200.0)
            .child(el().key("before").role("button").label("before").size(80.0, 24.0).focusable(true))
            .child(host)
            .child(el().key("after").role("button").label("after").size(80.0, 24.0).focusable(true));
        if s.modal_open {
            root = root.child(
                el().key("dialog")
                    .size(160.0, 80.0)
                    .modal(true, |_: &mut State| {})
                    .child(el().key("mbtn").role("button").label("ok").size(60.0, 24.0).focusable(true)),
            );
        }
        root
    }

    let slot = NativeView::new();
    let mut rt = Runtime::new(
        State { slot: slot.clone(), inert: false, disabled: false, opt_out: false, neg_tab: false, modal_open: false },
        view,
        (240.0, 200.0),
        test_env(1.0),
    );
    rt.set_tab_visits_controls(true);
    rt.frame(0.0);

    // Empty host is skipped by Tab.
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // Occupied host enters Tab order both forward and backward.
    slot.set_test_occupied(true);
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    shift_tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("before"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // Also admitted when both full_keyboard_access and tab_visits_controls are false
    // (macOS text-boxes-and-lists mode).
    rt.set_full_keyboard_access(false);
    rt.set_tab_visits_controls(false);
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("host"));
    rt.set_full_keyboard_access(true);
    rt.set_tab_visits_controls(true);

    // Skipped inside El::inert.
    rt.state.inert = true;
    rt.invalidate();
    rt.frame(0.016);
    tab(&mut rt);
    assert_ne!(focused_key(&rt).as_deref(), Some("host"));
    tab(&mut rt);
    assert_ne!(focused_key(&rt).as_deref(), Some("host"));
    rt.state.inert = false;

    // Skipped when disabled, focusable(false), or tab_index(-1).
    for mode in 0..3 {
        rt.state.disabled = mode == 0;
        rt.state.opt_out = mode == 1;
        rt.state.neg_tab = mode == 2;
        rt.invalidate();
        rt.frame(0.032 + mode as f64 * 0.016);
        let mut visited = HashSet::new();
        for _ in 0..3 {
            tab(&mut rt);
            let key = focused_key(&rt);
            assert_ne!(key.as_deref(), Some("host"), "mode={mode} should exclude host from tab order");
            if let Some(k) = key {
                visited.insert(k);
            }
        }
        assert!(visited.contains("before") && visited.contains("after"), "mode={mode} should still visit before and after");
    }
    rt.state.disabled = false;
    rt.state.opt_out = false;
    rt.state.neg_tab = false;

    // Skipped behind an active modal.
    rt.state.modal_open = true;
    rt.invalidate();
    rt.frame(0.080);
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("mbtn"));
    tab(&mut rt);
    assert_eq!(focused_key(&rt).as_deref(), Some("mbtn"));
}

#[test]
fn cache_layer_paint_keep_and_memo_swap_preserve_and_update_native_views() {
    struct State {
        slot: NativeView,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let slot = s.slot.clone();
        let key_id = slot.id().get();
        el().size(200.0, 200.0)
            .child(
                el().key("cached").size(100.0, 100.0).cache().child(
                    memo("nv-memo", key_id, move || {
                        el().key("host").size(60.0, 40.0).native_view(&slot)
                    }),
                ),
            )
            .child(el().key("sibling").absolute(120.0, s.tick as f32).size(10.0, 10.0).fill(Color::WHITE))
    }

    let first = NativeView::new();
    let second = NativeView::new();
    let mut rt = Runtime::new(State { slot: first.clone(), tick: 0 }, view, (200.0, 200.0), test_env(1.0));
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].view_id, first.id());

    // Moving an unrelated sibling keeps the cached native view live.
    rt.state.tick = 16;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].view_id, first.id());

    // Swapping the NativeView inside the memo updates Runtime::native_views().
    rt.state.slot = second.clone();
    rt.invalidate();
    rt.frame(0.032);
    assert_eq!(rt.native_views().len(), 1);
    assert_eq!(rt.native_views()[0].view_id, second.id());
}

#[test]
fn paint_carry_isolates_nested_paint_passes_from_live_native_views() {
    let slot = NativeView::new();
    let mut rt = Runtime::new(
        slot.clone(),
        |s, _| el().size(120.0, 80.0).native_view(s),
        (200.0, 200.0),
        test_env(1.0),
    );
    rt.frame(0.0);
    let baseline = rt.native_views().to_vec();
    assert_eq!(baseline.len(), 1);

    {
        let mut guard = rt.core_mut().carry_paint(false);
        let extra = baseline[0].clone();
        guard.paint.push_native_view(extra);
        assert_eq!(guard.paint.native_views().len(), 2);
    }
    assert_eq!(rt.native_views(), baseline.as_slice());
}

#[test]
fn accessibility_tree_exposes_native_view_host_as_group() {
    let slot = NativeView::new();
    let mut rt = Runtime::new(
        slot,
        |s, _| el().size(200.0, 200.0).child(el().key("map").label("City map").size(120.0, 80.0).native_view(s)),
        (200.0, 200.0),
        test_env(1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_tree();
    let found = tree
        .nodes
        .iter()
        .find(|(_, node)| node.label() == Some("City map"));
    assert!(found.is_some(), "hosted native view node must appear in accessibility tree");
    if let Some((_, node)) = found {
        assert_eq!(node.role(), rune_a11y::Role::Group);
    }
}

#[test]
fn paint_order_dedup_matching_and_transaction_settle_gate() {
    let a = NativeView::new();
    let b = NativeView::new();
    let mut rt = Runtime::new(
        (a.clone(), b.clone(), false),
        |s, _| {
            let first = el().key("a").absolute(0.0, 0.0).size(50.0, 50.0).native_view(&s.0);
            let first = if s.2 { first.raise() } else { first };
            el().size(200.0, 200.0)
                .child(first)
                .child(el().key("b").absolute(20.0, 20.0).size(50.0, 50.0).native_view(&s.1))
        },
        (200.0, 200.0),
        test_env(1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.native_views().len(), 2);
    assert_eq!(rt.native_views()[0].view_id, a.id());
    assert_eq!(rt.native_views()[1].view_id, b.id());

    let shown: Vec<AppliedState> = rt.native_views().iter().map(|d| AppliedState::from_draw(d, 1.0)).collect();
    assert!(shown_matches_draws(&shown, rt.native_views(), 1.0));

    // Raising `a` flips paint order and invalidates `shown_matches_draws`.
    rt.state.2 = true;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(rt.native_views()[0].view_id, b.id());
    assert_eq!(rt.native_views()[1].view_id, a.id());
    assert!(!shown_matches_draws(&shown, rt.native_views(), 1.0));

    // Duplicate slot in one frame: last draw wins in paint order.
    let dup = vec![rt.native_views()[0].clone(), rt.native_views()[1].clone(), rt.native_views()[0].clone()];
    assert_eq!(dedup_last_indices(&dup), vec![1, 2]);

    // PresentFlag coordinates native_views independently from materials.
    let mut flag = PresentFlag::default();
    assert_eq!(flag.native_views(true), Some(true));
    assert_eq!(flag.materials(true), None);
    assert_eq!(flag.materials(false), None);
    assert!(flag.written());
    assert_eq!(flag.native_views(false), Some(false));
    assert!(!flag.written());

    // Static settle drops transactions after STATIC_SETTLE_FRAMES unchanged frames.
    let mut static_frames = 0u8;
    for _ in 1..STATIC_SETTLE_FRAMES {
        assert_eq!(material_sync_flag(false, &mut static_frames), None);
    }
    assert_eq!(material_sync_flag(false, &mut static_frames), Some(false));
    assert_eq!(material_sync_flag(true, &mut static_frames), Some(true));
    assert_eq!(static_frames, 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn presented_detects_native_view_changes_without_retaining_slot() {
    use crate::window::Presented;

    let cfg = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 200,
        height: 100,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: Vec::new(),
        color_space: Default::default(),
    };
    struct State {
        slot: Option<NativeView>,
        x: f32,
        inert: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().size(200.0, 100.0);
        if let Some(slot) = &s.slot {
            let mut host = el().key("nv").absolute(s.x, 10.0).size(60.0, 40.0).native_view(slot);
            if s.inert {
                host = el().inert().child(host);
            }
            root = root.child(host);
        }
        root
    }

    let slot = NativeView::new();
    let weak = slot.downgrade();
    let mut rt = Runtime::new(State { slot: Some(slot), x: 10.0, inert: false }, view, (200.0, 100.0), test_env(1.0));
    rt.frame(0.0);

    let mut presented = None;
    Presented::record(&mut presented, &rt, &cfg, false);
    assert!(presented.as_ref().is_some_and(|p| p.unchanged(&rt, &cfg, false, None)));

    // Moving the native view invalidates the idle snapshot even with zero GPU instances.
    rt.state.x = 24.0;
    rt.invalidate();
    rt.frame(0.016);
    assert!(presented.as_ref().is_some_and(|p| !p.unchanged(&rt, &cfg, false, None)));
    Presented::record(&mut presented, &rt, &cfg, false);
    assert!(presented.as_ref().is_some_and(|p| p.unchanged(&rt, &cfg, false, None)));

    // Toggling `inert` invalidates the idle snapshot.
    rt.state.inert = true;
    rt.invalidate();
    rt.frame(0.032);
    assert!(presented.as_ref().is_some_and(|p| !p.unchanged(&rt, &cfg, false, None)));
    Presented::record(&mut presented, &rt, &cfg, false);

    // Dropping the last clone + unmounting releases NativeViewInner even while `presented` is kept.
    rt.state.slot = None;
    rt.invalidate();
    rt.frame(0.048);
    assert_eq!(weak.strong_count(), 0, "Presented must not keep a dropped NativeView alive");
    assert!(presented.as_ref().is_some_and(|p| !p.unchanged(&rt, &cfg, false, None)));
}

#[test]
fn rounded_ancestor_clip_propagates_scales_nests_insets_and_clears() {
    use super::cutout::{ClipCutout, ClipMask};
    use crate::NativeViewRoundedClip;

    #[derive(Clone, Copy)]
    enum Mode {
        None,
        Zero,
        ZeroCorners,
        CardBottomFlush,
        CardInsetClear,
        CardWithBorder,
        NestedInnerWins,
        NestedInnerClearFallsThrough,
    }

    struct State {
        slot: NativeView,
        mode: Mode,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let content = match s.mode {
            Mode::None => el().key("nv").absolute(10.0, 60.0).size(120.0, 60.0).native_view(&s.slot),
            Mode::Zero => el().key("c").absolute(10.0, 20.0).size(120.0, 100.0).clip_rounded(0.0).child(
                el().key("nv").absolute(0.0, 40.0).size(120.0, 60.0).native_view(&s.slot),
            ),
            Mode::ZeroCorners => el().key("c").absolute(10.0, 20.0).size(120.0, 100.0).clip_corners([0.0; 4]).child(
                el().key("nv").absolute(0.0, 40.0).size(120.0, 60.0).native_view(&s.slot),
            ),
            Mode::CardBottomFlush => el().key("c").absolute(10.0, 20.0).size(120.0, 100.0).radius(12.0).clip_rounded(12.0).child(
                el().key("nv").absolute(0.0, 40.0).size(120.0, 60.0).native_view(&s.slot),
            ),
            Mode::CardInsetClear => el().key("c").absolute(10.0, 20.0).size(120.0, 100.0).clip_rounded(12.0).child(
                el().key("nv").absolute(20.0, 20.0).size(80.0, 60.0).native_view(&s.slot),
            ),
            Mode::CardWithBorder => el().key("c").absolute(10.0, 20.0).size(120.0, 100.0).border(2.0, Color::WHITE).clip_rounded(12.0).child(
                el().key("nv").absolute(0.0, 0.0).size(120.0, 100.0).native_view(&s.slot),
            ),
            Mode::NestedInnerWins => el().key("outer").absolute(10.0, 20.0).size(120.0, 100.0).clip_rounded(24.0).child(
                el().key("inner").absolute(0.0, 0.0).size(120.0, 100.0).clip_corners([4.0, 8.0, 12.0, 6.0]).child(
                    el().key("nv").absolute(0.0, 40.0).size(120.0, 60.0).native_view(&s.slot),
                ),
            ),
            Mode::NestedInnerClearFallsThrough => el().key("outer").absolute(10.0, 20.0).size(120.0, 100.0).clip_rounded(24.0).child(
                el().key("inner").absolute(0.0, 0.0).size(120.0, 100.0).clip_corners([0.0, 0.0, 10.0, 10.0]).child(
                    el().key("nv").absolute(0.0, 0.0).size(120.0, 30.0).native_view(&s.slot),
                ),
            ),
        };
        el().size(300.0, 200.0).instant_changes().child(content)
    }

    let mut rt = Runtime::new(State { slot: NativeView::new(), mode: Mode::None }, view, (300.0, 200.0), test_env(2.0));
    let mut now = 0.0_f64;
    let mut step = |rt: &mut Runtime<State>, mode: Mode| {
        rt.update(|s, tx| {
            s.mode = mode;
            tx.instant();
        });
        rt.frame(now);
        now += 0.016;
        assert_eq!(rt.native_views().len(), 1);
        rt.native_views()[0].clone()
    };

    assert_eq!(step(&mut rt, Mode::None).rounded_clip, None);
    assert_eq!(step(&mut rt, Mode::Zero).rounded_clip, None);
    assert_eq!(step(&mut rt, Mode::ZeroCorners).rounded_clip, None);

    // Bottom-flush child inside 2x-scaled card at (10, 20, 120, 100), r = 12pt -> 24px.
    let card = step(&mut rt, Mode::CardBottomFlush);
    assert_eq!(card.rounded_clip, Some(NativeViewRoundedClip { rect: [20.0, 40.0, 240.0, 200.0], radii: [24.0; 4] }));
    assert_eq!(card.rounded_clip_points(2.0), Some(([10.0, 20.0, 120.0, 100.0], [12.0; 4])));

    // AppliedState translates into ClipView-local window points ([0, 0, 120, 60] -> card at y = -40).
    let applied = AppliedState::from_draw(&card, 2.0);
    assert_eq!(applied.rounded_clip, Some(ClipCutout { rect: [0.0, -40.0, 120.0, 100.0], radii: [12.0; 4] }));
    let mask = ClipMask::new(applied.clip_frame[2], applied.clip_frame[3], Vec::new()).with_rounded_clip(applied.rounded_clip);
    assert!(mask.occludes_point(1.0, 59.0), "bottom-left corner spandrel must pass through hit tests");
    assert!(mask.occludes_point(119.0, 59.0), "bottom-right corner spandrel must pass through hit tests");
    assert!(!mask.occludes_point(1.0, 1.0), "top-left corner is clear of card's top curve");
    assert!(!mask.occludes_point(60.0, 30.0), "interior must remain interactive");
    let shown = vec![applied];
    assert!(shown_matches_draws(&shown, rt.native_views(), 2.0));

    // Padded child clear of all four corner zones stays None.
    assert_eq!(step(&mut rt, Mode::CardInsetClear).rounded_clip, None);

    // 2pt border insets card rect by 2pt (4px) and reduces radii to 10pt (20px).
    let bordered = step(&mut rt, Mode::CardWithBorder);
    assert_eq!(bordered.rounded_clip, Some(NativeViewRoundedClip { rect: [24.0, 44.0, 232.0, 192.0], radii: [20.0; 4] }));

    // Nested rounded clips: nearest touching ancestor wins; non-touching inner falls through.
    let nested = step(&mut rt, Mode::NestedInnerWins);
    assert_eq!(nested.rounded_clip, Some(NativeViewRoundedClip { rect: [20.0, 40.0, 240.0, 200.0], radii: [8.0, 16.0, 24.0, 12.0] }));
    let through = step(&mut rt, Mode::NestedInnerClearFallsThrough);
    assert_eq!(through.rounded_clip, Some(NativeViewRoundedClip { rect: [20.0, 40.0, 240.0, 200.0], radii: [48.0; 4] }));

    // Removing the rounded clip clears back to None and invalidates `shown_matches_draws`.
    let cleared = step(&mut rt, Mode::None);
    assert_eq!(cleared.rounded_clip, None);
    assert!(!shown_matches_draws(&shown, rt.native_views(), 2.0));
    assert!(ClipMask::default().is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn presented_detects_rounded_ancestor_clip_changes() {
    use crate::window::Presented;

    let cfg = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 200,
        height: 120,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: Vec::new(),
        color_space: Default::default(),
    };
    struct State {
        slot: NativeView,
        radius: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(200.0, 120.0).child(
            el().key("card").absolute(0.0, 0.0).size(200.0, 120.0).clip_rounded(s.radius).child(
                el().key("nv").absolute(0.0, 20.0).size(200.0, 100.0).native_view(&s.slot),
            ),
        )
    }

    let mut rt = Runtime::new(State { slot: NativeView::new(), radius: 12.0 }, view, (200.0, 120.0), test_env(1.0));
    rt.frame(0.0);
    let mut presented = None;
    Presented::record(&mut presented, &rt, &cfg, false);
    assert!(presented.as_ref().is_some_and(|p| p.unchanged(&rt, &cfg, false, None)));

    rt.state.radius = 0.0;
    rt.invalidate();
    rt.frame(0.016);
    assert_eq!(rt.native_views()[0].rounded_clip, None);
    assert!(presented.as_ref().is_some_and(|p| !p.unchanged(&rt, &cfg, false, None)));
}
#[test]
fn named_slot_and_forwards_keys_are_shared_across_clones() {
    let unnamed = NativeView::new();
    assert_eq!(unnamed.name(), None);
    assert!(!unnamed.forwards_keys());

    let empty = NativeView::named("");
    assert_eq!(empty.name(), None);

    let named = NativeView::named("details-pane");
    let clone = named.clone();
    assert_eq!(named.name(), Some("details-pane"));
    assert_eq!(clone.name(), Some("details-pane"));

    let owned = NativeView::named(String::from("inspector"));
    assert_eq!(owned.name(), Some("inspector"));

    assert!(!named.forwards_keys());
    named.set_forwards_keys(true);
    assert!(named.forwards_keys());
    assert!(clone.forwards_keys());
    clone.set_forwards_keys(false);
    assert!(!named.forwards_keys());
}

#[test]
fn web_key_native_view_routes_keymap_and_escape_without_stealing_typing() {
    use crate::{ActionScope, KeyBinding, KeySequence, Keymap};
    use rune_json::json;

    struct State {
        slot: NativeView,
        fired: Vec<&'static str>,
        popover_open: bool,
        modal_open: bool,
        app_on_key_calls: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .size(400.0, 300.0)
            .on_action_id("palette.open", |s: &mut State, _| {
                s.fired.push("palette.open");
                true
            })
            .on_action_id("fallback.j", |s: &mut State, _| {
                s.fired.push("fallback.j");
                true
            })
            .child(el().key("nv").size(300.0, 200.0).native_view(&s.slot));
        if s.popover_open {
            root = root.child(
                el().key("pop").size(100.0, 60.0).on_escape(|s: &mut State, _| {
                    s.popover_open = false;
                }),
            );
        }
        if s.modal_open {
            root = root.child(
                el().key("dlg").size(120.0, 80.0).modal(true, |s: &mut State| {
                    s.modal_open = false;
                }),
            );
        }
        root
    }

    let slot = NativeView::named("editor");
    slot.set_occupied(true);
    slot.set_forwards_keys(true);
    let init = State { slot, fired: Vec::new(), popover_open: false, modal_open: false, app_on_key_calls: 0 };
    let mut rt = Runtime::new(init, view, (400.0, 300.0), test_env(1.0));
    rt.on_key = Some(|s, _, _| { s.app_on_key_calls += 1; true });
    rt.frame(0.0);

    let mac = cfg!(target_os = "macos");
    let nv_key = |key: &str, code: &str, primary: bool| json!({
        "kind": "key", "key": key, "code": code,
        "ctrl": primary && !mac, "meta": primary && mac, "shift": false, "alt": false,
        "native_view": true, "editable": true,
    });
    // Without a keymap installed, non-Escape forwarded keys do not even queue work.
    assert!(!rt.web_key(&nv_key("k", "KeyK", true)));

    rt.set_keymap(Keymap::new().bind("mod+k", "palette.open").with_binding(
        KeyBinding::new(KeySequence::new("j"), "fallback.j").scope(ActionScope::WindowFallback),
    ));
    rt.frame(0.0);

    // Bound chord fires once and reports consumed.
    rt.core_mut().take_key_consumed();
    assert!(rt.web_key(&nv_key("k", "KeyK", true)));
    rt.frame(0.0);
    assert!(rt.core_mut().take_key_consumed());
    assert_eq!(rt.state.fired, vec!["palette.open"]);

    // Unbound chord (e.g. Cmd/Ctrl+B) is ignored and never falls through to App::on_key.
    assert!(rt.web_key(&nv_key("b", "KeyB", true)));
    rt.frame(0.0);
    assert!(!rt.core_mut().take_key_consumed());
    assert_eq!(rt.state.app_on_key_calls, 0);

    // Bare typing key from an editable hosted target does not trigger WindowFallback bindings.
    assert!(rt.web_key(&nv_key("j", "KeyJ", false)));
    rt.frame(0.0);
    assert!(!rt.core_mut().take_key_consumed());
    assert_eq!(rt.state.fired, vec!["palette.open"]);

    // Escape is ignored when no popover or modal is open.
    let esc = nv_key("Escape", "Escape", false);
    assert!(rt.web_key(&esc));
    rt.frame(0.0);
    assert!(!rt.core_mut().take_key_consumed());

    // Escape closes an open `El::on_escape` popover and reports consumed.
    rt.state.popover_open = true;
    rt.invalidate();
    rt.frame(0.0);
    assert!(rt.web_key(&esc));
    rt.frame(0.0);
    assert!(rt.core_mut().take_key_consumed());
    assert!(!rt.state.popover_open);

    // Escape dismisses an open `El::modal` and reports consumed.
    rt.state.modal_open = true;
    rt.invalidate();
    rt.frame(0.0);
    assert!(rt.web_key(&esc));
    rt.frame(0.0);
    assert!(rt.core_mut().take_key_consumed());
    assert!(!rt.state.modal_open);
}
