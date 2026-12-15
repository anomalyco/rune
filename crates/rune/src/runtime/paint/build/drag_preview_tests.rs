use crate::app_drag::{DEFAULT_DRAG_PREVIEW_OPACITY, PayloadDragOutcome, PayloadHoverPhase, reset_global_for_test};
use crate::render::{Instance, Kind};
use crate::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, text};

struct DragTestGuard;

impl DragTestGuard {
    fn acquire() -> Self {
        reset_global_for_test();
        Self
    }
}

impl Drop for DragTestGuard {
    fn drop(&mut self) {
        reset_global_for_test();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RowId(u32);

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn approx_eq(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.05
}

fn assert_rect_approx(actual: Option<[f32; 4]>, expected: [f32; 4], label: &str) {
    let r = actual.unwrap_or_else(|| panic!("{label}: expected Some({expected:?}), got None"));
    assert!(
        approx_eq(r[0], expected[0])
            && approx_eq(r[1], expected[1])
            && approx_eq(r[2], expected[2])
            && approx_eq(r[3], expected[3]),
        "{label}: expected {expected:?}, got {r:?}"
    );
}

fn find_layer_opacity(instances: &[Instance], expected: f32) -> bool {
    instances
        .iter()
        .any(|inst| inst.kind() == Some(Kind::Layer) && (inst.fill[3] - expected).abs() < 0.01)
}

#[derive(Default)]
struct MaterialPreviewApp {
    dragging: bool,
}

fn material_preview_view(s: &MaterialPreviewApp, _: &mut Cx<MaterialPreviewApp>) -> El {
    let src = el()
        .key("mat-row")
        .absolute(20.0, 40.0)
        .size(200.0, 60.0)
        .radius(12.0)
        .system_material(crate::SystemMaterial::Glass)
        .opacity(if s.dragging { 0.5 } else { 1.0 })
        .drag_payload(RowId(9))
        .drag_threshold(4.0)
        .on_payload_drag_start(|s: &mut MaterialPreviewApp, _, _| s.dragging = true)
        .on_payload_drag_end(|s: &mut MaterialPreviewApp, _, _| s.dragging = false);
    col().w_full().h_full().child(src)
}

#[test]
fn drag_preview_with_system_material_does_not_leak_materials_into_live_frame() {
    let _g = DragTestGuard::acquire();
    let mut rt = Runtime::new(MaterialPreviewApp::default(), material_preview_view, (400.0, 300.0), Env::new(true, 1.0));
    rt.paint.set_native_materials(false);
    rt.frame(0.0);
    rt.frame(0.5 / 60.0);
    let baseline = rt.system_materials().to_vec();
    assert_eq!(baseline.len(), 1, "the live source row records exactly one material");

    rt.pointer_down(60.0, 60.0);
    rt.pointer_move(160.0, 160.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert!(rt.app_drag_preview_rect().is_some(), "material ghost preview drawn");
    assert_eq!(
        rt.system_materials().len(),
        baseline.len(),
        "drag preview must not append its ghost material draws to the live window frame"
    );
    assert_eq!(rt.system_materials()[0].rect, baseline[0].rect, "the live material's rect is unchanged");

    rt.pointer_up(160.0, 160.0);
    rt.frame(2.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.system_materials().len(), baseline.len(), "no material draws linger after the drop");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

fn find_rect_instance(instances: &[Instance], expected: [f32; 4]) -> Option<&Instance> {
    instances.iter().find(|inst| {
        inst.kind() == Some(Kind::Rect)
            && approx_eq(inst.rect[0], expected[0])
            && approx_eq(inst.rect[1], expected[1])
            && approx_eq(inst.rect[2], expected[2])
            && approx_eq(inst.rect[3], expected[3])
    })
}

fn find_rect_at(instances: &[Instance], expected: [f32; 4]) -> bool {
    find_rect_instance(instances, expected).is_some()
}

#[derive(Default)]
struct CustomPreviewApp {
    label: String,
    selected_count: usize,
    dragging: bool,
    hovers: Vec<PayloadHoverPhase>,
    drops: Vec<u32>,
    ends: Vec<PayloadDragOutcome>,
    ghost_offset: [f32; 2],
    preview_opacity: Option<f32>,
    chip_mode: bool,
}

fn custom_preview_view(s: &CustomPreviewApp, _: &mut Cx<CustomPreviewApp>) -> El {
    let mut src = el()
        .key("row")
        .absolute(20.0, 40.0)
        .size(240.0, 36.0)
        .fill(rgb(0.15, 0.2, 0.28))
        .opacity(if s.dragging { 0.5 } else { 1.0 })
        .drag_payload(RowId(42))
        .drag_threshold(5.0)
        .drag_ghost_offset(s.ghost_offset[0], s.ghost_offset[1])
        .drag_preview(|s: &CustomPreviewApp| {
            if s.chip_mode {
                let w = 80.0 + s.selected_count as f32 * 10.0;
                el().size(w, 28.0)
                    .fill(rgb(0.2, 0.5, 0.9))
                    .radius(6.0)
                    .child(text(format!("{} selected", s.selected_count)))
            } else {
                // Percent w_full() must resolve against the 240pt source row, not the 600pt viewport.
                el().w_full()
                    .h(36.0)
                    .fill(rgb(0.2, 0.6, 0.9))
                    .child(text(s.label.clone()))
            }
        })
        .on_payload_drag_start(|s: &mut CustomPreviewApp, _, _| {
            s.dragging = true;
            if s.selected_count == 0 {
                s.selected_count = 3;
            }
        })
        .on_payload_drag_end(|s: &mut CustomPreviewApp, outcome, _| {
            s.dragging = false;
            s.ends.push(outcome);
        });
    if let Some(alpha) = s.preview_opacity {
        src = src.drag_preview_opacity(alpha);
    }
    let target = el()
        .key("target")
        .absolute(320.0, 120.0)
        .size(160.0, 120.0)
        .fill(rgb(0.1, 0.1, 0.12))
        .accepts_payload(|_: &CustomPreviewApp, p| p.is::<RowId>())
        .on_payload_hover(|s: &mut CustomPreviewApp, h, _| {
            s.hovers.push(h.phase());
            if h.entered() {
                s.selected_count = 5;
            }
        })
        .on_payload_drop_as(|s: &mut CustomPreviewApp, r: &RowId, _, _| s.drops.push(r.0));
    col().w_full().h_full().child(src).child(target)
}

#[test]
fn custom_drag_preview_follows_pointer_at_grab_and_ghost_offset_without_blocking_targets() {
    let _g = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        CustomPreviewApp {
            label: "Row Alpha".into(),
            ghost_offset: [6.0, -4.0],
            preview_opacity: Some(0.95),
            ..Default::default()
        },
        custom_preview_view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let baseline_instances = rt.instances.len();
    assert_eq!(rt.app_drag_preview_rect(), None);

    // Press at (80, 55) inside row (20..260, 40..76) -> grab_offset = [60, 15].
    rt.pointer_down(80.0, 55.0);
    rt.pointer_move(82.0, 55.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.app_drag_preview_rect(), None);

    // Move past threshold to (140, 110): top-left = (140 - 60 + 6, 110 - 15 - 4) = (86, 91), size = (240, 36).
    assert!(rt.observe_pointer(140.0, 110.0));
    rt.frame(2.0 / 60.0);
    assert!(rt.is_app_dragging());
    let info = rt.active_app_drag().expect("active drag");
    assert_eq!(info.grab_offset(), [60.0, 15.0]);
    assert_eq!(info.source_size(), [240.0, 36.0]);
    assert_eq!(info.pointer(), Some([140.0, 110.0]));
    assert_eq!(info.preview_opacity(), Some(0.95));
    assert_rect_approx(rt.app_drag_preview_rect(), [86.0, 91.0, 240.0, 36.0], "initial custom preview");
    assert!(find_layer_opacity(&rt.instances, 0.95), "preview wrapped in 0.95 opacity layer");
    assert!(find_rect_at(&rt.instances, [86.0, 91.0, 240.0, 36.0]), "preview rect painted at expected offset");
    // Preview sits above the entire tree (after baseline instances).
    assert!(rt.instances.len() > baseline_instances);

    // Moving over empty space updates preview with ZERO view commits.
    let commits_before = rt.stats.commits;
    assert!(rt.observe_pointer(210.0, 175.0), "pointer move during drag must schedule a frame");
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.stats.commits, commits_before, "plain preview motion must not rebuild view");
    assert_rect_approx(rt.app_drag_preview_rect(), [156.0, 156.0, 240.0, 36.0], "moved custom preview");
    assert!(find_rect_at(&rt.instances, [156.0, 156.0, 240.0, 36.0]));

    // Presenting another frame with no new input still keeps the preview drawn at the pointer.
    rt.frame(4.0 / 60.0);
    assert_rect_approx(rt.app_drag_preview_rect(), [156.0, 156.0, 240.0, 36.0], "presented frame preview");

    // Drag directly onto target (320..480, 120..240): raised preview must NOT block hover or drop.
    rt.pointer_move(360.0, 160.0);
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("target"));
    assert_rect_approx(rt.app_drag_preview_rect(), [306.0, 141.0, 240.0, 36.0], "over target preview");

    rt.pointer_up(360.0, 160.0);
    rt.frame(6.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.state.drops, [42]);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Dropped]);
    assert_eq!(rt.app_drag_preview_rect(), None, "preview disappears after drop");
    assert_eq!(rt.instances.len(), baseline_instances, "no lingering preview instances after drop");
}

#[test]
fn custom_drag_preview_sees_drag_start_and_hover_state_and_clamps_small_chip_grab() {
    let _g = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        CustomPreviewApp { chip_mode: true, ..Default::default() },
        custom_preview_view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Grab near the right edge of the 240pt row at x = 230 (grab_x = 210, grab_y = 15).
    rt.pointer_down(230.0, 55.0);
    rt.pointer_move(250.0, 80.0);
    rt.frame(1.0 / 60.0);
    // on_payload_drag_start set selected_count = 3 -> chip width = 80 + 30 = 110.
    // grab_x (210) clamps to chip width (110) so the chip stays attached to the pointer.
    assert_rect_approx(rt.app_drag_preview_rect(), [140.0, 65.0, 110.0, 28.0], "chip after start");

    // Hovering target updates selected_count = 5 -> chip rebuilds to width = 130.
    rt.pointer_move(360.0, 160.0);
    rt.frame(2.0 / 60.0);
    assert_rect_approx(rt.app_drag_preview_rect(), [230.0, 145.0, 130.0, 28.0], "chip after hover commit");

    // Escape removes preview immediately.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(3.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert_eq!(rt.app_drag_preview_rect(), None);
    assert_eq!(rt.state.ends, [PayloadDragOutcome::Escaped]);
}

#[derive(Default)]
struct LabelApp {
    ghost_offset: [f32; 2],
    opacity: Option<f32>,
}

fn label_view(s: &LabelApp, _: &mut Cx<LabelApp>) -> El {
    let mut src = el()
        .key("src")
        .absolute(10.0, 10.0)
        .size(200.0, 32.0)
        .fill(rgb(0.2, 0.2, 0.2))
        .drag_payload(RowId(1))
        .drag_preview_label("Item")
        .drag_ghost_offset(s.ghost_offset[0], s.ghost_offset[1])
        .drag_threshold(4.0);
    if let Some(a) = s.opacity {
        src = src.drag_preview_opacity(a);
    }
    col().w_full().h_full().child(src)
}

#[test]
fn drag_preview_label_renders_pill_at_pointer_plus_ghost_offset_and_zero_opacity_suppresses() {
    let _g = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        LabelApp { ghost_offset: [10.0, 12.0], opacity: None },
        label_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let base_len = rt.instances.len();

    rt.pointer_down(150.0, 24.0);
    rt.pointer_move(180.0, 90.0);
    rt.frame(1.0 / 60.0);
    let r = rt.app_drag_preview_rect().expect("label pill drawn");
    assert!(approx_eq(r[0], 190.0) && approx_eq(r[1], 102.0), "pill anchored at pointer + ghost_offset, got {r:?}");
    assert!(r[2] > 20.0 && r[3] > 16.0, "pill has positive laid-out bounds: {r:?}");
    assert!(rt.instances.len() > base_len, "pill emits GPU instances");

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.app_drag_preview_rect(), None);
    assert_eq!(rt.instances.len(), base_len);

    // Explicit opacity 0.0 suppresses preview while keeping drag metadata active.
    rt.state.opacity = Some(0.0);
    rt.invalidate();
    rt.frame(3.0 / 60.0);
    let base_len2 = rt.instances.len();
    rt.pointer_down(40.0, 24.0);
    rt.pointer_move(80.0, 80.0);
    rt.frame(4.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert_eq!(rt.active_app_drag().and_then(|d| d.preview_opacity()), Some(0.0));
    assert_eq!(rt.app_drag_preview_rect(), None);
    assert_eq!(rt.instances.len(), base_len2);
}

#[derive(Default)]
struct SourceGhostApp {
    dragging: bool,
    hide_source: bool,
    opacity: Option<f32>,
}

fn source_ghost_view(s: &SourceGhostApp, _: &mut Cx<SourceGhostApp>) -> El {
    let mut root = col().w_full().h_full();
    if !s.hide_source {
        let mut src = el()
            .key("row")
            .absolute(30.0, 50.0)
            .size(180.0, 40.0)
            .fill(rgb(0.3, 0.5, 0.7))
            .opacity(if s.dragging { 0.5 } else { 1.0 })
            .drag_payload(RowId(7))
            .drag_threshold(4.0)
            .on_payload_drag_start(|s: &mut SourceGhostApp, _, _| s.dragging = true)
            .on_payload_drag_end(|s: &mut SourceGhostApp, _, _| s.dragging = false)
            .child(text("Source Row"));
        if let Some(a) = s.opacity {
            src = src.drag_preview_opacity(a);
        }
        root = root.child(src);
    }
    root
}

#[test]
fn default_source_snapshot_draws_at_configured_opacity_and_survives_dim_and_unmount() {
    let _g = DragTestGuard::acquire();
    let mut rt = Runtime::new(
        SourceGhostApp { opacity: Some(0.75), ..Default::default() },
        source_ghost_view,
        (500.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Grab at (70, 62) inside (30..210, 50..90) -> grab_offset = [40, 12].
    rt.pointer_down(70.0, 62.0);
    rt.pointer_move(140.0, 122.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dragging, "source row dimmed to 0.5");
    assert_rect_approx(rt.app_drag_preview_rect(), [100.0, 110.0, 180.0, 40.0], "source snapshot rect");
    assert!(find_layer_opacity(&rt.instances, 0.75), "snapshot uses configured 0.75 opacity");
    assert!(find_rect_at(&rt.instances, [100.0, 110.0, 180.0, 40.0]));

    // Unmount source mid-drag: snapshot still follows pointer cleanly.
    rt.state.hide_source = true;
    rt.invalidate();
    rt.pointer_move(240.0, 172.0);
    rt.frame(2.0 / 60.0);
    assert_rect_approx(rt.app_drag_preview_rect(), [200.0, 160.0, 180.0, 40.0], "snapshot survives unmount");
    assert!(find_rect_at(&rt.instances, [200.0, 160.0, 180.0, 40.0]));

    rt.cancel_pointer();
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.app_drag_preview_rect(), None);

    // Default opacity (when drag_preview_opacity is omitted) is DEFAULT_DRAG_PREVIEW_OPACITY.
    rt.state.hide_source = false;
    rt.state.opacity = None;
    rt.invalidate();
    rt.frame(4.0 / 60.0);
    rt.pointer_down(70.0, 62.0);
    rt.pointer_move(140.0, 122.0);
    rt.frame(5.0 / 60.0);
    assert!(find_layer_opacity(&rt.instances, DEFAULT_DRAG_PREVIEW_OPACITY));
}

#[derive(Default)]
struct CxTxDragApp {
    read_pointer: bool,
    view_runs: usize,
    seen_cx_pointer: std::cell::RefCell<Option<[f32; 2]>>,
    seen_tx_pointers: Vec<Option<[f32; 2]>>,
}

fn cx_tx_drag_view(s: &CxTxDragApp, cx: &mut Cx<CxTxDragApp>) -> El {
    let seen_ptr = if s.read_pointer {
        cx.active_app_drag().and_then(|d| d.pointer())
    } else {
        let _ = cx.is_app_dragging();
        None
    };
    *s.seen_cx_pointer.borrow_mut() = seen_ptr;
    col().w_full().h_full()
        .child(
            el().key("src")
                .absolute(10.0, 10.0)
                .size(80.0, 30.0)
                .drag_payload(RowId(3))
                .drag_threshold(4.0)
                .on_payload_drag_start(|s: &mut CxTxDragApp, _, tx| {
                    s.seen_tx_pointers.push(tx.active_app_drag().and_then(|d| d.pointer()));
                }),
        )
        .child(
            el().key("dst")
                .absolute(120.0, 10.0)
                .size(200.0, 200.0)
                .on_payload_hover(|s: &mut CxTxDragApp, _, tx| {
                    s.seen_tx_pointers.push(tx.active_app_drag().and_then(|d| d.pointer()));
                })
                .on_payload_drop(|_: &mut CxTxDragApp, _, _, _| {}),
        )
}

#[test]
fn cx_and_tx_active_app_drag_expose_pointer_and_only_rebuild_views_that_read_it() {
    let _g = DragTestGuard::acquire();

    // 1. View reading cx.active_app_drag() receives live window pointer on every move.
    let mut rt = Runtime::new(
        CxTxDragApp { read_pointer: true, ..Default::default() },
        cx_tx_drag_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(*rt.state.seen_cx_pointer.borrow(), None);

    rt.pointer_down(30.0, 20.0);
    rt.pointer_move(60.0, 25.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(*rt.state.seen_cx_pointer.borrow(), Some([60.0, 25.0]));
    assert_eq!(rt.state.seen_tx_pointers, [Some([60.0, 25.0])]);

    // Move over empty space (no hover target): view re-commits because it read cx.active_app_drag().
    rt.pointer_move(75.0, 100.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(*rt.state.seen_cx_pointer.borrow(), Some([75.0, 100.0]));

    // Move onto target: tx.active_app_drag() inside on_payload_hover sees the pointer too.
    rt.pointer_move(160.0, 80.0);
    rt.frame(3.0 / 60.0);
    assert_eq!(*rt.state.seen_cx_pointer.borrow(), Some([160.0, 80.0]));
    assert_eq!(rt.state.seen_tx_pointers.last().copied().flatten(), Some([160.0, 80.0]));

    rt.pointer_up(160.0, 80.0);
    rt.frame(4.0 / 60.0);
    assert_eq!(*rt.state.seen_cx_pointer.borrow(), None);

    // 2. View reading only cx.is_app_dragging() does NOT rebuild on empty-space pointer moves.
    let mut rt2 = Runtime::new(
        CxTxDragApp { read_pointer: false, ..Default::default() },
        cx_tx_drag_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt2.frame(0.0);
    rt2.pointer_down(30.0, 20.0);
    rt2.pointer_move(60.0, 25.0);
    rt2.frame(1.0 / 60.0);
    let commits_after_start = rt2.stats.commits;
    rt2.pointer_move(75.0, 100.0);
    rt2.frame(2.0 / 60.0);
    rt2.pointer_move(85.0, 120.0);
    rt2.frame(3.0 / 60.0);
    assert_eq!(rt2.stats.commits, commits_after_start, "cx.is_app_dragging() must not commit on pointer moves");
    let _ = rt2.state.view_runs;
}

#[derive(Default)]
struct PeerWin;

fn peer_win_view(_: &PeerWin, _: &mut Cx<PeerWin>) -> El {
    col().w_full().h_full().child(el().size(200.0, 200.0))
}

#[test]
fn cross_window_preview_transfers_across_scales_and_clears_on_leave_cover_and_remote_escape() {
    let _g = DragTestGuard::acquire();
    // Window A at 2x scale, Window B (different state type!) at 1x scale.
    let mut rt_a = Runtime::new(
        CustomPreviewApp { label: "Cross Win".into(), ..Default::default() },
        custom_preview_view,
        (600.0, 400.0),
        Env::new(true, 2.0),
    );
    let mut rt_b = Runtime::new(
        PeerWin,
        peer_win_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_a.frame(0.0);
    rt_b.frame(0.0);
    let b_base = rt_b.instances.len();

    // Start drag in Window A at (80, 55) -> grab_offset = [60, 15], size = [240, 36].
    rt_a.pointer_down(80.0, 55.0);
    rt_a.pointer_move(140.0, 110.0);
    rt_a.frame(1.0 / 60.0);
    assert_rect_approx(rt_a.app_drag_preview_rect(), [80.0, 95.0, 240.0, 36.0], "window A preview");
    assert_eq!(rt_b.app_drag_preview_rect(), None);

    // Another window covers Window A: track_covered_app_drag_move returns true (needs redraw)
    // and clears Window A's preview on the next frame.
    assert!(rt_a.core_mut().track_covered_app_drag_move(150.0, 115.0));
    rt_a.frame(2.0 / 60.0);
    assert_eq!(rt_a.app_drag_preview_rect(), None, "covered window clears preview");

    // Pointer enters Window B at (100, 70): Window B draws the same 240x36 preview at 1x scale!
    rt_b.pointer_move(100.0, 70.0);
    rt_b.frame(2.0 / 60.0);
    assert_rect_approx(rt_b.app_drag_preview_rect(), [40.0, 55.0, 240.0, 36.0], "window B preview");
    assert!(rt_b.instances.len() > b_base);
    assert!(find_rect_at(&rt_b.instances, [40.0, 55.0, 240.0, 36.0]));

    // Escape in Window A ends the drag: Window B reports has_app_drag_pending() so host wakes it
    // to clear the preview even though Window B had no hovered drop target.
    rt_a.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt_a.frame(3.0 / 60.0);
    assert!(!rt_b.is_app_dragging());
    assert!(rt_b.core().has_app_drag_pending(), "window B must wake to clear stale drawn preview");
    rt_b.frame(3.0 / 60.0);
    assert_eq!(rt_b.app_drag_preview_rect(), None);
    assert_eq!(rt_b.instances.len(), b_base);
}

#[test]
fn source_snapshot_preserves_screen_box_own_scale_without_double_scaling() {
    let _g = DragTestGuard::acquire();

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(600.0, 400.0)
            .origin(0.0, 0.0)
            .scale(0.5)
            .child(
                el().key("card")
                    .absolute(80.0, 60.0)
                    .size(100.0, 40.0)
                    .origin(0.0, 0.0)
                    .screen_box(true)
                    .scale(1.5)
                    .radius(8.0)
                    .border(2.0, rgb(1.0, 1.0, 1.0))
                    .fill(rgb(0.2, 0.5, 0.8))
                    .drag_payload(RowId(11))
                    .drag_threshold(4.0)
                    .child(
                        el().key("badge")
                            .absolute(10.0, 8.0)
                            .size(20.0, 10.0)
                            .radius(4.0)
                            .fill(rgb(0.9, 0.8, 0.2)),
                    ),
            )
            .child(
                el().key("card_xy")
                    .absolute(80.0, 260.0)
                    .size(100.0, 40.0)
                    .origin(0.0, 0.0)
                    .screen_box(true)
                    .scale_xy(1.5, 1.5)
                    .radius(8.0)
                    .border(2.0, rgb(1.0, 1.0, 1.0))
                    .fill(rgb(0.6, 0.3, 0.7))
                    .drag_payload(RowId(12))
                    .drag_threshold(4.0),
            )
            .child(
                el().key("card_nss")
                    .absolute(400.0, 60.0)
                    .size(100.0, 40.0)
                    .origin(0.0, 0.0)
                    .screen_box(true)
                    .scale(1.5)
                    .non_scaling_strokes(true)
                    .radius(8.0)
                    .border(2.0, rgb(1.0, 1.0, 1.0))
                    .fill(rgb(0.2, 0.7, 0.4))
                    .drag_payload(RowId(13))
                    .drag_threshold(4.0),
            )
            .child(
                el().key("card_thin")
                    .absolute(400.0, 260.0)
                    .size(100.0, 40.0)
                    .origin(0.0, 0.0)
                    .screen_box(true)
                    .scale(1.5)
                    .radius(8.0)
                    .border(1.0, rgb(1.0, 1.0, 1.0))
                    .outline(1.0, 1.0, rgb(1.0, 0.5, 0.2))
                    .fill(rgb(0.3, 0.4, 0.8))
                    .drag_payload(RowId(14))
                    .drag_threshold(4.0),
            )
    }

    let mut rt = Runtime::new((), view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let baseline = rt.instances.len();

    let live_card = find_rect_instance(&rt.instances, [40.0, 30.0, 150.0, 60.0]).expect("live card rect");
    assert!(
        live_card.radii.iter().all(|&r| approx_eq(r, 12.0)),
        "live 1.5x card with radius 8 must draw radius 12, got {:?}",
        live_card.radii,
    );
    assert!(approx_eq(live_card.params[0], 3.0), "live 1.5x card border width 2 must draw 3, got {}", live_card.params[0]);

    let live_thin = find_rect_instance(&rt.instances, [200.0, 130.0, 150.0, 60.0]).expect("live 1pt border card rect");
    let live_thin_bw = live_thin.params[0];
    assert!(
        approx_eq(live_thin_bw, 1.5),
        "live 1.5x card with 1pt border at 1x DPI must draw 1.5px, got {live_thin_bw}",
    );
    let live_thin_outline = find_rect_instance(&rt.instances, [197.0, 127.0, 156.0, 66.0]).expect("live 1pt outline rect");
    let live_thin_ow = live_thin_outline.params[0];
    assert!(
        approx_eq(live_thin_ow, 1.5),
        "live 1.5x card with 1pt outline at 1x DPI must draw 1.5px, got {live_thin_ow}",
    );

    // "card": 100x40 screen_box(true).scale(1.5) under 0.5x ancestor -> drawn at [40, 30, 150, 60].
    // Grab at (120, 50) -> grab_offset = [80, 20]; drag to (280, 220) -> ghost at [200, 200, 150, 60].
    rt.pointer_down(120.0, 50.0);
    rt.pointer_move(280.0, 220.0);
    rt.frame(1.0 / 60.0);
    assert_rect_approx(rt.app_drag_preview_rect(), [200.0, 200.0, 150.0, 60.0], "screen_box scale(1.5) ghost rect");
    assert!(rt.instances.len() > baseline);
    let preview = &rt.instances[baseline..];
    let card_ghost = find_rect_instance(preview, [200.0, 200.0, 150.0, 60.0])
        .expect("screen_box(true).scale(1.5) ghost must draw at 150x60, not double-scaled 225x90");
    assert!(
        card_ghost.radii.iter().all(|&r| approx_eq(r, 12.0)),
        "dragged 1.5x card must preserve scaled corner radius 12 (not unscaled 8), got {:?}",
        card_ghost.radii,
    );
    assert!(
        approx_eq(card_ghost.params[0], 3.0),
        "dragged 1.5x card must preserve scaled border width 3 (not unscaled 2), got {}",
        card_ghost.params[0],
    );
    assert!(!find_rect_at(preview, [200.0, 200.0, 225.0, 90.0]));
    let badge_ghost = find_rect_instance(preview, [215.0, 212.0, 30.0, 15.0])
        .expect("child badge inside screen_box(true).scale(1.5) ghost must keep 1.5x drawn geometry");
    assert!(
        badge_ghost.radii.iter().all(|&r| approx_eq(r, 6.0)),
        "dragged child badge must preserve 1.5x corner radius 6, got {:?}",
        badge_ghost.radii,
    );

    rt.cancel_pointer();
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.app_drag_preview_rect(), None);

    // "card_xy": 100x40 screen_box(true).scale_xy(1.5, 1.5) under 0.5x ancestor -> drawn at [40, 130, 150, 60].
    rt.pointer_down(90.0, 150.0);
    rt.pointer_move(250.0, 240.0);
    rt.frame(3.0 / 60.0);
    assert_rect_approx(rt.app_drag_preview_rect(), [200.0, 220.0, 150.0, 60.0], "screen_box scale_xy ghost rect");
    assert!(rt.instances.len() > baseline);
    let preview_xy = &rt.instances[baseline..];
    let card_xy_ghost = find_rect_instance(preview_xy, [200.0, 220.0, 150.0, 60.0])
        .expect("screen_box(true).scale_xy(1.5, 1.5) ghost must draw at 150x60 without double-scaling");
    assert!(
        card_xy_ghost.radii.iter().all(|&r| approx_eq(r, 12.0)),
        "dragged 1.5x scale_xy card must preserve scaled corner radius 12 (not unscaled 8), got {:?}",
        card_xy_ghost.radii,
    );
    assert!(
        approx_eq(card_xy_ghost.params[0], 3.0),
        "dragged 1.5x scale_xy card must preserve scaled border width 3, got {}",
        card_xy_ghost.params[0],
    );
    assert!(!find_rect_at(preview_xy, [200.0, 220.0, 225.0, 90.0]));

    rt.cancel_pointer();
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.app_drag_preview_rect(), None);

    // "card_nss": screen_box(true).scale(1.5).non_scaling_strokes(true) -> drawn at [200, 30, 150, 60].
    // Corner radius scales to 12 while border width stays in screen units (2).
    rt.pointer_down(250.0, 50.0);
    rt.pointer_move(250.0, 240.0);
    rt.frame(5.0 / 60.0);
    assert_rect_approx(rt.app_drag_preview_rect(), [200.0, 220.0, 150.0, 60.0], "screen_box non_scaling_strokes ghost rect");
    let preview_nss = &rt.instances[baseline..];
    let card_nss_ghost = find_rect_instance(preview_nss, [200.0, 220.0, 150.0, 60.0])
        .expect("screen_box(true).scale(1.5).non_scaling_strokes(true) ghost rect");
    assert!(
        card_nss_ghost.radii.iter().all(|&r| approx_eq(r, 12.0)),
        "dragged non_scaling_strokes card must still scale corner radius to 12, got {:?}",
        card_nss_ghost.radii,
    );
    assert!(
        approx_eq(card_nss_ghost.params[0], 2.0),
        "dragged non_scaling_strokes card must keep unscaled border width 2, got {}",
        card_nss_ghost.params[0],
    );

    rt.cancel_pointer();
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.app_drag_preview_rect(), None);

    // "card_thin": 1x DPI 1.0pt border + 1.0pt outline (offset 1.0pt) at 1.5x screen_box scale
    // draws 1.5px live (line_width snaps 1.0pt -> 1px before scaling by 1.5x). Drag preview must
    // match live paint (1.5px) instead of snapping pre-scaled 1.5pt down to 1px.
    rt.pointer_down(250.0, 150.0);
    rt.pointer_move(250.0, 240.0);
    rt.frame(7.0 / 60.0);
    assert_rect_approx(rt.app_drag_preview_rect(), [200.0, 220.0, 150.0, 60.0], "screen_box 1pt border ghost rect");
    let preview_thin = &rt.instances[baseline..];
    let card_thin_ghost = find_rect_instance(preview_thin, [200.0, 220.0, 150.0, 60.0])
        .expect("screen_box(true).scale(1.5) 1pt border ghost rect");
    assert!(
        approx_eq(card_thin_ghost.params[0], live_thin_bw),
        "dragged 1.5x 1pt border at 1x DPI must match live {live_thin_bw}px (not snapped 1px), got {}",
        card_thin_ghost.params[0],
    );
    let outline_thin_ghost = find_rect_instance(preview_thin, [197.0, 217.0, 156.0, 66.0])
        .expect("screen_box(true).scale(1.5) 1pt outline ghost rect must match live offset and width");
    assert!(
        approx_eq(outline_thin_ghost.params[0], live_thin_ow),
        "dragged 1.5x 1pt outline at 1x DPI must match live {live_thin_ow}px (not snapped 1px), got {}",
        outline_thin_ghost.params[0],
    );
    assert!(
        outline_thin_ghost.radii.iter().all(|&r| approx_eq(r, 15.0)),
        "dragged 1.5x 1pt outline must match live outer radius 15, got {:?}",
        outline_thin_ghost.radii,
    );

    rt.cancel_pointer();
    rt.frame(8.0 / 60.0);
    assert_eq!(rt.app_drag_preview_rect(), None);
}

fn filtered_preview_view(_: &(), _: &mut Cx<()>) -> El {
    let vivid = rgb(0.9, 0.2, 0.3);
    el().size(400.0, 320.0)
        .child(
            el().key("filtered-card")
                .absolute(20.0, 20.0)
                .size(120.0, 60.0)
                .fill(Color::WHITE)
                .grayscale(1.0)
                .brightness(0.5)
                .drag_payload(RowId(7))
                .drag_threshold(4.0)
                .child(
                    el().absolute(10.0, 10.0)
                        .size(40.0, 40.0)
                        .fill(vivid)
                        .drop_shadow(0.0, 6.0, 8.0, vivid),
                ),
        )
        .child(
            el().key("smart-inv-card")
                .absolute(20.0, 120.0)
                .size(120.0, 60.0)
                .fill(Color::WHITE)
                .ignores_invert_colors(true)
                .drag_payload(RowId(8))
                .drag_threshold(4.0)
                .child(
                    el().absolute(10.0, 10.0)
                        .size(40.0, 40.0)
                        .fill(vivid)
                        .drop_shadow(0.0, 6.0, 8.0, vivid),
                ),
        )
}

#[test]
fn drag_preview_propagates_brightness_color_matrix_and_smart_invert() {
    let _g = DragTestGuard::acquire();
    let approx4 = |a: [f32; 4], b: [f32; 4]| (0..4).all(|k| (a[k] - b[k]).abs() <= 1e-4);

    let mut rt = Runtime::new((), filtered_preview_view, (400.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let baseline = rt.instances.len();
    let live_ds_len = rt.core().layer_drop_shadows().len();
    assert_eq!(live_ds_len, 2);
    let live_filtered_fill = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(Kind::Rect) && approx_eq(i.rect[1], 30.0) && approx_eq(i.rect[2], 40.0))
        .expect("live filtered child rect")
        .fill;
    let live_filtered_ds = rt.core().layer_drop_shadows()[0].shadows[0].color;

    // 1. Inherited grayscale(1.0) + brightness(0.5) propagates to preview primitives & drop_shadow.
    rt.pointer_down(40.0, 40.0);
    rt.pointer_move(200.0, 200.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert_eq!(rt.core().layer_drop_shadows().len(), live_ds_len + 1);
    let preview_fill = rt.instances[baseline..]
        .iter()
        .find(|i| i.kind() == Some(Kind::Rect) && approx_eq(i.rect[2], 40.0))
        .expect("preview child rect")
        .fill;
    let preview_ds = rt.core().layer_drop_shadows()[live_ds_len].shadows[0].color;
    assert!(approx4(preview_fill, live_filtered_fill), "preview fill {preview_fill:?} != live {live_filtered_fill:?}");
    assert!(approx4(preview_ds, live_filtered_ds), "preview drop_shadow {preview_ds:?} != live {live_filtered_ds:?}");
    rt.cancel_pointer();
    rt.frame(2.0 / 60.0);

    // 2. Inherited Smart Invert exemption (`ignores_invert_colors(true)`) propagates in preview.
    rt.set_invert_colors(true);
    rt.frame(3.0 / 60.0);
    let inv_baseline = rt.instances.len();
    let live_inv_fill = rt
        .instances
        .iter()
        .find(|i| i.kind() == Some(Kind::Rect) && approx_eq(i.rect[1], 130.0) && approx_eq(i.rect[2], 40.0))
        .expect("live Smart Invert child rect")
        .fill;
    let live_inv_ds = rt.core().layer_drop_shadows()[1].shadows[0].color;
    rt.pointer_down(40.0, 140.0);
    rt.pointer_move(200.0, 200.0);
    rt.frame(4.0 / 60.0);
    assert!(rt.is_app_dragging());
    assert_eq!(rt.core().layer_drop_shadows().len(), live_ds_len + 1);
    let preview_inv_fill = rt.instances[inv_baseline..]
        .iter()
        .find(|i| i.kind() == Some(Kind::Rect) && approx_eq(i.rect[2], 40.0))
        .expect("preview Smart Invert child rect")
        .fill;
    let preview_inv_ds = rt.core().layer_drop_shadows()[live_ds_len].shadows[0].color;
    assert!(approx4(preview_inv_fill, live_inv_fill), "preview Smart Invert fill {preview_inv_fill:?} != live {live_inv_fill:?}");
    assert!(approx4(preview_inv_ds, live_inv_ds), "preview Smart Invert drop_shadow {preview_inv_ds:?} != live {live_inv_ds:?}");
    rt.cancel_pointer();
    rt.frame(5.0 / 60.0);
}
