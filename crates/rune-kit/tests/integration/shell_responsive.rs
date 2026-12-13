//! Headless integration tests for `SplitView::main_min_width` (non-destructive inspector-then-sidebar
//! suppression, restoration on widen, narrow toggle with/without `SidebarPeek`, and grip-drag
//! collapse/clamping) and `rune_kit::MasterDetail`.

use rune::{Cx, El, Env, Runtime, Spring, col, el};
use rune_kit::shell::{PaneState, SidebarPeek, SplitView, Toolbar};
use rune_kit::{Kit, MasterDetail};

use crate::support::{find, find_key, settle};

struct ShellApp {
    sidebar: PaneState,
    inspector: PaneState,
    main_min: Option<f32>,
    peek: Option<SidebarPeek>,
    flat: bool,
}

impl Default for ShellApp {
    fn default() -> Self {
        Self {
            sidebar: PaneState::new(264.0).range(180.0, 420.0),
            inspector: PaneState::new(280.0).range(180.0, 400.0),
            main_min: Some(380.0),
            peek: None,
            flat: false,
        }
    }
}

fn shell_view(s: &ShellApp, _: &mut Cx<ShellApp>) -> El {
    let k = Kit::neutral(true);
    let mut split = SplitView::new(col().key("body").w_full().h_full())
        .sidebar(&s.sidebar, |s: &mut ShellApp| &mut s.sidebar, col().key("side-body"))
        .inspector(&s.inspector, |s: &mut ShellApp| &mut s.inspector, col().key("insp-body"))
        .toolbar(Toolbar::new().title("Workspace"))
        .flat_main(s.flat)
        .reduced_motion(true);
    if let Some(min_w) = s.main_min {
        split = split.main_min_width(min_w);
    }
    if let Some(pk) = s.peek {
        split = split.sidebar_peek(pk);
    }
    split.build(&k)
}

fn shell_runtime(s: ShellApp, size: (f32, f32)) -> Runtime<ShellApp> {
    let mut rt = Runtime::new(s, shell_view, size, Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt
}

fn assert_close(got: f32, want: f32, label: &str) {
    assert!((got - want).abs() < 0.5, "{label}: got {got}, want {want}");
}

#[test]
fn split_view_main_min_width_suppresses_inspector_then_sidebar_and_restores_on_widen() {
    let mut rt = shell_runtime(ShellApp::default(), (1000.0, 600.0));

    // Wide (1000 - 264 - 280 = 456 >= 380): both panes docked.
    assert_close(find(&rt, "sidebar-pane").rect[2], 264.0, "wide sidebar");
    assert_close(find(&rt, "inspector-pane").rect[2], 280.0, "wide inspector");
    assert_close(find(&rt, "main-pane").rect[2], 456.0, "wide main");
    assert!(rt.state.sidebar.is_open() && rt.state.inspector.is_open());

    // 720 pt (720 - 264 - 280 = 176 < 380; 720 - 264 - 8 = 448 >= 380):
    // inspector suppressed first while PaneState::is_open() stays true.
    rt.set_viewport((720.0, 600.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(find(&rt, "sidebar-pane").rect[2], 264.0, "720 sidebar stays docked");
    assert_close(find(&rt, "inspector-pane").rect[2], 0.0, "720 inspector suppressed");
    assert_close(find(&rt, "main-pane").rect[2], 448.0, "720 main >= 380");
    assert!(rt.state.sidebar.is_open() && rt.state.inspector.is_open(), "saved open states preserved");

    // 600 pt (600 - 264 - 8 = 328 < 380): sidebar suppressed too, both is_open() still true.
    rt.set_viewport((600.0, 600.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(find(&rt, "sidebar-pane").rect[2], 0.0, "600 sidebar suppressed");
    assert_close(find(&rt, "inspector-pane").rect[2], 0.0, "600 inspector suppressed");
    assert_close(find(&rt, "main-pane").rect[2], 584.0, "600 main = 600 - 16 frame");
    assert!(rt.state.sidebar.is_open() && rt.state.inspector.is_open(), "both open states preserved");

    // Widen to 720 pt: sidebar automatically restores; inspector remains suppressed.
    rt.set_viewport((720.0, 600.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(find(&rt, "sidebar-pane").rect[2], 264.0, "720 restores sidebar");
    assert_close(find(&rt, "inspector-pane").rect[2], 0.0, "720 keeps inspector suppressed");

    // Widen to 960 pt (960 - 264 - 280 = 416 >= 380): inspector automatically restores too.
    rt.set_viewport((960.0, 600.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(find(&rt, "sidebar-pane").rect[2], 264.0, "960 sidebar docked");
    assert_close(find(&rt, "inspector-pane").rect[2], 280.0, "960 restores inspector");
    assert_close(find(&rt, "main-pane").rect[2], 416.0, "960 main width");
}

#[test]
fn split_view_narrow_toggle_without_peek_docks_sidebar_and_collapses_inspector() {
    // At 720 pt with sidebar closed and inspector open, inspector fits (720 - 8 - 280 = 432 >= 380).
    let mut rt = shell_runtime(
        ShellApp {
            sidebar: PaneState::new(264.0).range(180.0, 420.0).collapsed(),
            ..ShellApp::default()
        },
        (720.0, 600.0),
    );
    assert_close(find(&rt, "sidebar-pane").rect[2], 0.0, "sidebar starts closed");
    assert_close(find(&rt, "inspector-pane").rect[2], 280.0, "inspector fits at 720");

    // Pressing sidebar-toggle while narrow without SidebarPeek docks sidebar and collapses inspector.
    rt.click("sidebar-toggle");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sidebar.is_open(), "sidebar docked open");
    assert!(!rt.state.inspector.is_open(), "inspector collapsed to make room");
    assert_close(find(&rt, "sidebar-pane").rect[2], 264.0, "sidebar docked");
    assert_close(find(&rt, "inspector-pane").rect[2], 0.0, "inspector collapsed");
    assert_close(find(&rt, "main-pane").rect[2], 448.0, "main keeps >= 380");

    // Even below sidebar-only threshold (540 pt), toggling without peek collapses inspector and
    // docks sidebar; widening clears the override so re-narrowing suppresses again.
    rt.update(|s, _| s.inspector.set_open(true));
    rt.set_viewport((540.0, 600.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(find(&rt, "sidebar-pane").rect[2], 0.0, "540 suppresses sidebar");
    assert_close(find(&rt, "inspector-pane").rect[2], 0.0, "540 suppresses inspector");

    rt.click("sidebar-toggle");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sidebar.is_open() && !rt.state.inspector.is_open());
    assert_close(find(&rt, "sidebar-pane").rect[2], 264.0, "540 toggle force-docks sidebar");

    rt.set_viewport((900.0, 600.0), 1.0);
    settle(&mut rt, 1.0 / 60.0, 4);
    assert_close(find(&rt, "sidebar-pane").rect[2], 264.0, "900 stays docked");

    rt.set_viewport((540.0, 600.0), 1.0);
    settle(&mut rt, 1.0 / 60.0, 4);
    assert_close(find(&rt, "sidebar-pane").rect[2], 0.0, "re-narrowing to 540 suppresses sidebar again");
    assert!(rt.state.sidebar.is_open(), "re-suppression still preserves is_open()");
}

#[test]
fn split_view_narrow_toggle_uses_sidebar_peek_overlay_when_configured() {
    let mut rt = shell_runtime(
        ShellApp {
            peek: Some(SidebarPeek::new().spring(Spring::NONE)),
            ..ShellApp::default()
        },
        (540.0, 600.0),
    );
    // Both suppressed at 540 pt, both saved states intact.
    assert_close(find(&rt, "sidebar-pane").rect[2], 0.0, "540 sidebar suppressed");
    assert_close(find(&rt, "inspector-pane").rect[2], 0.0, "540 inspector suppressed");
    assert!(rt.state.sidebar.is_open() && rt.state.inspector.is_open());
    assert!(find_key(&rt, "sidebar-peek-edge").is_some(), "peek edge zone active while suppressed");

    // Clicking sidebar-toggle opens sidebar as a floating peek overlay without mutating is_open()
    // or shrinking main-pane.
    rt.click("sidebar-toggle");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sidebar.is_peeking(), "narrow toggle opens peek overlay");
    assert!(rt.state.sidebar.is_open() && rt.state.inspector.is_open(), "saved open states untouched");
    assert_close(find(&rt, "sidebar-pane").rect[2], 0.0, "peek does not consume docked layout width");
    assert_close(find(&rt, "main-pane").rect[2], 524.0, "main pane stays full width under peek");
    assert!(find_key(&rt, "sidebar-peek-hold").is_some(), "peek hold zone mounted");

    // Clicking sidebar-toggle again dismisses the peek overlay.
    rt.click("sidebar-toggle");
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.sidebar.is_peeking(), "second toggle dismisses peek");
    assert!(rt.state.sidebar.is_open() && rt.state.inspector.is_open());

    // Open peek again, then widen to 720 pt: sidebar docks cleanly and clears narrow peek.
    rt.click("sidebar-toggle");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sidebar.is_peeking());
    rt.set_viewport((720.0, 600.0), 1.0);
    settle(&mut rt, 1.0 / 60.0, 4);
    assert_close(find(&rt, "sidebar-pane").rect[2], 264.0, "720 docks sidebar back");
    assert!(!rt.state.sidebar.is_peeking(), "widening clears narrow peek");

    // Widen to 960 pt: inspector automatically restores too.
    rt.set_viewport((960.0, 600.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(find(&rt, "inspector-pane").rect[2], 280.0, "960 restores inspector");
}

#[test]
fn split_view_grip_drag_wider_collapses_inspector_and_clamps_to_main_min_width() {
    let mut rt = shell_runtime(
        ShellApp {
            sidebar: PaneState::new(240.0).range(180.0, 420.0),
            inspector: PaneState::new(280.0).range(180.0, 400.0),
            main_min: Some(380.0),
            ..ShellApp::default()
        },
        (940.0, 600.0),
    );
    // 940 - 240 - 280 = 420 >= 380: both open.
    assert_close(find(&rt, "main-pane").rect[2], 420.0, "initial main width");

    // Dragging sidebar grip +80 pt (240 -> 320) would crowd main to 340 < 380, so inspector
    // collapses; cancelling the drag restores both sidebar width and inspector openness.
    let (gx, gy) = rt.find("sidebar-grip").expect("sidebar-grip");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx + 80.0, gy);
    rt.frame(1.0 / 60.0);
    assert_close(rt.state.sidebar.width(), 320.0, "sidebar widened to 320");
    assert!(!rt.state.inspector.is_open(), "inspector collapsed during widening drag");
    assert_close(find(&rt, "main-pane").rect[2], 612.0, "main reclaims inspector width");

    rt.cancel_pointer();
    rt.frame(1.0 / 60.0);
    assert_close(rt.state.sidebar.width(), 240.0, "cancelled drag restores sidebar width");
    assert!(rt.state.inspector.is_open(), "cancelled drag restores auto-collapsed inspector");

    // Committing the drag keeps inspector collapsed.
    let (gx, gy) = rt.find("sidebar-grip").expect("sidebar-grip");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx + 80.0, gy);
    rt.pointer_up(gx + 80.0, gy);
    rt.frame(1.0 / 60.0);
    assert_close(rt.state.sidebar.width(), 320.0, "committed sidebar width");
    assert!(!rt.state.inspector.is_open(), "committed drag keeps inspector collapsed");

    // At 720 pt with inspector closed, dragging sidebar wider clamps at 720 - 8 - 380 = 332 pt so
    // main never drops below main_min_width.
    rt.update(|s, _| s.sidebar.set_width(240.0));
    rt.set_viewport((720.0, 600.0), 1.0);
    rt.frame(1.0 / 60.0);
    let (gx, gy) = rt.find("sidebar-grip").expect("sidebar-grip");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx + 180.0, gy);
    rt.pointer_up(gx + 180.0, gy);
    rt.frame(1.0 / 60.0);
    assert_close(rt.state.sidebar.width(), 332.0, "sidebar clamped to preserve 380 pt main");
    assert_close(find(&rt, "main-pane").rect[2], 380.0, "main stays at main_min_width");
}

#[test]
fn master_detail_facade_stacks_below_breakpoint() {
    fn md_view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().w_full().h_full().child(
            MasterDetail::new(el().key("list").h(100.0), el().key("form").h(160.0))
                .master_width(200.0)
                .detail_min_width(300.0)
                .gap(16.0)
                .build(&k),
        )
    }
    let mut rt = Runtime::new((), md_view, (640.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_close(find(&rt, "master-detail-master").rect[2], 200.0, "wide master");
    assert_close(find(&rt, "master-detail-detail").rect[2], 424.0, "wide detail");

    rt.set_viewport((480.0, 400.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_close(find(&rt, "master-detail-master").rect[2], 480.0, "stacked master full width");
    assert_close(find(&rt, "master-detail-detail").rect[2], 480.0, "stacked detail full width");
    assert_close(find(&rt, "master-detail-detail").rect[1], 116.0, "stacked detail below master + gap");
}