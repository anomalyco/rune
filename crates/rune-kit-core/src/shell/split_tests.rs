use std::time::Duration;

use rune::runtime::ElementInfo;
use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime, Spring, TitlebarAction, col, el};

use super::super::pane::Peek;
use super::{Direction, DragDirection, Page, PaneState, SidebarPeek, SidebarToggle, SplitView, Toolbar, grip_direction};
use crate::Kit;

#[test]
fn grip_direction_flips_horizontal_direction_only_in_rtl() {
    // Leading sidebar grip: widens rightward in LTR, leftward in RTL.
    assert_eq!(grip_direction(true, Direction::Ltr), DragDirection::Forward);
    assert_eq!(grip_direction(true, Direction::Auto), DragDirection::Forward);
    assert_eq!(grip_direction(true, Direction::Rtl), DragDirection::Reversed);
    // Trailing inspector grip: widens leftward in LTR, rightward in RTL.
    assert_eq!(grip_direction(false, Direction::Ltr), DragDirection::Reversed);
    assert_eq!(grip_direction(false, Direction::Auto), DragDirection::Reversed);
    assert_eq!(grip_direction(false, Direction::Rtl), DragDirection::Forward);
}

fn probe_drag<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) -> Option<TitlebarAction> {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    let mut action = rt.take_titlebar_action();
    if action.is_none() {
        rt.pointer_move(x + 10.0, y);
        action = rt.take_titlebar_action();
    }
    rt.pointer_up(x, y);
    rt.frame(1.0);
    action
}

#[test]
fn split_view_page_and_toolbar_window_drag_opt_out_and_propagation() {
    struct S {
        sidebar: PaneState,
        split_drag: Option<bool>,
        toolbar_drag: Option<bool>,
        with_toolbar: bool,
        with_titlebar: bool,
        drag_first: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> rune::El {
        let k = Kit::neutral(true);
        let mut split = SplitView::new(col().key("body").w_full().h_full())
            .sidebar(&s.sidebar, |s: &mut S| &mut s.sidebar, col().key("side"))
            .titlebar(s.with_titlebar)
            .toolbar_in_panel()
            .frame_inset(10.0)
            .reduced_motion(true);
        let build_tb = || {
            let tb = Toolbar::new().title("Docs");
            match s.toolbar_drag {
                Some(on) => tb.window_drag(on),
                None => tb,
            }
        };
        if s.drag_first {
            if let Some(on) = s.split_drag { split = split.window_drag(on); }
            if s.with_toolbar { split = split.toolbar(build_tb()); }
        } else {
            if s.with_toolbar { split = split.toolbar(build_tb()); }
            if let Some(on) = s.split_drag { split = split.window_drag(on); }
        }
        split.build(&k)
    }

    let mut rt = Runtime::new(
        S {
            sidebar: PaneState::new(240.0),
            split_drag: None,
            toolbar_drag: None,
            with_toolbar: true,
            with_titlebar: true,
            drag_first: false,
        },
        view,
        (800.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    let drag = Some(TitlebarAction::Drag);
    // Default: sidebar-titlebar, titlebar-strip, and toolbar all drag the window.
    assert_eq!(probe_drag(&mut rt, 180.0, 24.0), drag, "default sidebar-titlebar drags");
    assert_eq!(probe_drag(&mut rt, 400.0, 5.0), drag, "default titlebar-strip drags");
    assert_eq!(probe_drag(&mut rt, 320.0, 34.0), drag, "default toolbar drags");

    // SplitView::window_drag(false) disables all three regardless of builder order.
    for drag_first in [false, true] {
        rt.update(|s, tx| {
            s.split_drag = Some(false);
            s.toolbar_drag = None;
            s.with_toolbar = true;
            s.drag_first = drag_first;
            tx.instant();
        });
        rt.frame(0.0);
        assert_eq!(probe_drag(&mut rt, 180.0, 24.0), None);
        assert_eq!(probe_drag(&mut rt, 400.0, 5.0), None);
        assert_eq!(probe_drag(&mut rt, 320.0, 34.0), None);
    }

    // Default (omitted) empty toolbar also inherits SplitView::window_drag(false).
    rt.update(|s, tx| { s.with_toolbar = false; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(probe_drag(&mut rt, 180.0, 24.0), None);
    assert_eq!(probe_drag(&mut rt, 400.0, 5.0), None);
    assert_eq!(probe_drag(&mut rt, 320.0, 34.0), None);

    // Explicit Toolbar::window_drag(true) overrides SplitView::window_drag(false).
    rt.update(|s, tx| { s.with_toolbar = true; s.toolbar_drag = Some(true); tx.instant(); });
    rt.frame(0.0);
    assert_eq!(probe_drag(&mut rt, 180.0, 24.0), None);
    assert_eq!(probe_drag(&mut rt, 400.0, 5.0), None);
    assert_eq!(probe_drag(&mut rt, 320.0, 34.0), drag);

    // Explicit Toolbar::window_drag(false) overrides default draggable SplitView.
    rt.update(|s, tx| { s.split_drag = None; s.toolbar_drag = Some(false); tx.instant(); });
    rt.frame(0.0);
    assert_eq!(probe_drag(&mut rt, 180.0, 24.0), drag);
    assert_eq!(probe_drag(&mut rt, 400.0, 5.0), drag);
    assert_eq!(probe_drag(&mut rt, 320.0, 34.0), None);

    // SplitView::titlebar(false).window_drag(false) disables drag on a supplied toolbar too.
    rt.update(|s, tx| { s.with_titlebar = false; s.split_drag = Some(false); s.toolbar_drag = None; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(probe_drag(&mut rt, 320.0, 34.0), None);

    // Page forwards window_drag(false) and preserves explicit Toolbar::window_drag(true).
    let run_page = |page_drag: Option<bool>, tb_drag: Option<bool>| {
        let mut prt = Runtime::new(
            (page_drag, tb_drag),
            |&(page_drag, tb_drag): &(Option<bool>, Option<bool>), _: &mut Cx<(Option<bool>, Option<bool>)>| {
                let k = Kit::neutral(true);
                let mut p = Page::new(el().w_full().h_full()).toolbar_in_panel().frame_inset(10.0);
                if let Some(on) = page_drag { p = p.window_drag(on); }
                if let Some(on) = tb_drag { p = p.toolbar(Toolbar::new().title("Settings").window_drag(on)); }
                else { p = p.title("Settings"); }
                p.build(&k)
            },
            (600.0, 300.0),
            Env::new(true, 1.0),
        );
        prt.frame(0.0);
        (probe_drag(&mut prt, 120.0, 5.0), probe_drag(&mut prt, 120.0, 34.0))
    };
    assert_eq!(run_page(None, None), (drag, drag));
    assert_eq!(run_page(Some(false), None), (None, None));
    assert_eq!(run_page(Some(false), Some(true)), (None, drag));
    assert_eq!(run_page(None, Some(false)), (drag, None));

    // Standalone Toolbar defaults to draggable and honors window_drag(false).
    let run_tb = |tb_drag: Option<bool>| {
        let mut trt = Runtime::new(
            tb_drag,
            |&tb_drag: &Option<bool>, _: &mut Cx<Option<bool>>| {
                let k = Kit::neutral(true);
                let tb = Toolbar::new().title("Solo");
                col().w_full().child(match tb_drag { Some(on) => tb.window_drag(on), None => tb }.build(&k))
            },
            (400.0, 120.0),
            Env::new(true, 1.0),
        );
        trt.frame(0.0);
        probe_drag(&mut trt, 40.0, 24.0)
    };
    assert_eq!(run_tb(None), drag);
    assert_eq!(run_tb(Some(false)), None);
    assert_eq!(run_tb(Some(true)), drag);
}

#[test]
fn peek_and_dock_never_raise_and_mount_zones_inside_split() {
    struct S {
        sidebar: PaneState,
    }
    fn view(s: &S, _: &mut Cx<S>) -> rune::El {
        let k = Kit::neutral(true);
        SplitView::new(col().key("body").w_full().h_full())
            .sidebar(&s.sidebar, |s: &mut S| &mut s.sidebar, col().key("side").w_full().h_full())
            .frame_inset(8.0)
            .toolbar_in_panel()
            .sidebar_toggle(SidebarToggle::new().in_header())
            .sidebar_peek(
                SidebarPeek::new()
                    .edge(16.0, Duration::from_millis(40))
                    .below(56.0)
                    .hold(15.0, Duration::from_millis(100))
                    .spring(Spring::NONE)
                    .reduced_motion_fade(0.0),
            )
            .reduced_motion(true)
            .build(&k)
    }

    fn live<'a>(els: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .unwrap_or_else(|| panic!("missing live element `{key}`"))
    }

    fn assert_no_raise(els: &[ElementInfo], phase: &str, expect_grip: bool) {
        let keys: &[&str] = if expect_grip {
            &["sidebar-pane", "pane-content", "pane-surface", "sidebar-toggle", "sidebar-grip"]
        } else {
            &["sidebar-pane", "pane-content", "pane-surface", "sidebar-toggle"]
        };
        for &key in keys {
            assert!(!live(els, key).raised, "{phase}: `{key}` must stay in local paint order, not .raise()");
        }
    }

    fn assert_zone_in_split(els: &[ElementInfo], key: &str, expected_rect: [f32; 4]) {
        let zone = live(els, key);
        let parent = zone.parent.and_then(|p| els[p].key.as_deref());
        assert_eq!(parent, Some("split"), "`{key}` must mount inside `split` so `sidebar-pane` orders above it");
        assert_eq!(zone.rect, expected_rect, "`{key}` rect must match full shell bounds");
    }

    let mut rt = Runtime::new(
        S { sidebar: PaneState::new(236.0) },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    // Pinned (`Peek::None`).
    assert_eq!(rt.state.sidebar.peek_phase(), Peek::None);
    assert_no_raise(&rt.elements(), "pinned", true);

    // Collapsed (`Peek::None`): edge zone lives in `split`.
    rt.update(|s, tx| { s.sidebar.set_open(false); tx.instant(); });
    rt.frame(0.0);
    assert_eq!(rt.state.sidebar.peek_phase(), Peek::None);
    let els = rt.elements();
    assert_no_raise(&els, "collapsed", false);
    assert_zone_in_split(&els, "sidebar-peek-edge", [0.0, 56.0, 24.0, 544.0]);

    // Peeking (`Peek::Shown`): hold zone lives in `split`.
    rt.update(|s, tx| { s.sidebar.peek(); tx.instant(); });
    rt.frame(0.0);
    assert_eq!(rt.state.sidebar.peek_phase(), Peek::Shown);
    let els = rt.elements();
    assert_no_raise(&els, "peek-shown", false);
    assert_zone_in_split(&els, "sidebar-peek-hold", [0.0, 0.0, 251.0, 600.0]);

    // Left (`Peek::Left`): edge zone returns inside `split`.
    rt.update(|s, tx| { s.sidebar.end_peek(); tx.instant(); });
    rt.frame(0.0);
    assert_eq!(rt.state.sidebar.peek_phase(), Peek::Left);
    let els = rt.elements();
    assert_no_raise(&els, "peek-left", false);
    assert_zone_in_split(&els, "sidebar-peek-edge", [0.0, 56.0, 24.0, 544.0]);

    // Docked from peek (`Peek::Docked`): remains unraised with grip present.
    rt.update(|s, tx| { s.sidebar.peek(); tx.instant(); });
    rt.frame(0.0);
    rt.update(|s, tx| { s.sidebar.set_open(true); tx.instant(); });
    rt.frame(0.0);
    assert_eq!(rt.state.sidebar.peek_phase(), Peek::Docked);
    assert_no_raise(&rt.elements(), "peek-docked", true);
}

#[test]
fn pane_state_snap_detents_is_default_and_guards() {
    fn assert_copy_eq<T: Copy + Clone + std::fmt::Debug + PartialEq>(_: T) {}

    // Default behavior (no snap threshold) leaves nearby drags unsnapped.
    let mut unsnapped = PaneState::new(255.0).range(180.0, 450.0);
    assert!(unsnapped.is_default());
    assert_eq!(unsnapped.snap_threshold(), 0.0);
    unsnapped.drag_to(262.0);
    assert_eq!(unsnapped.width(), 262.0);
    assert!(!unsnapped.is_default());

    // Snapping covers default + app-given detents, and detents widen with a later range().
    let mut p = PaneState::new(255.0)
        .snap(15.0)
        .detents([340.0, 600.0, f32::NAN])
        .range(180.0, 450.0);
    assert_copy_eq(p);
    assert_eq!(p.snap_detents(), &[340.0, 600.0]);
    p.drag_to(262.0);
    assert_eq!(p.width(), 255.0);
    assert!(p.is_default());
    p.drag_to(332.0);
    assert_eq!(p.width(), 340.0);
    assert!(!p.is_default());
    // Default wins ties with an equidistant detent.
    p.set_detents([275.0]);
    p.drag_to(265.0);
    assert_eq!(p.width(), 255.0);
    assert!(p.is_default());
    // Out-of-range detent activates once range() widens to include it.
    let mut wide = PaneState::new(255.0).snap(15.0).detents([600.0]).range(180.0, 700.0);
    wide.drag_to(590.0);
    assert_eq!(wide.width(), 600.0);
    // set_width never snaps; reset_width restores is_default().
    wide.set_width(260.0);
    assert_eq!(wide.width(), 260.0);
    assert!(!wide.is_default());
    wide.reset_width();
    assert!(wide.is_default());

    // A default near max can still be dragged free to max via the grip.
    let mut near_max = PaneState::new(445.0).range(180.0, 450.0).snap(15.0);
    near_max.press_grip([445.0, 100.0]);
    assert!(!near_max.drag_grip([455.0, 100.0], 10.0, DragDirection::Forward));
    assert_eq!(near_max.width(), 445.0);
    assert!(near_max.drag_grip([470.0, 100.0], 25.0, DragDirection::Forward));
    assert_eq!(near_max.width(), 450.0);
    near_max.release_grip(false);

    // Auto-collapse below half of min still wins over a wide snap threshold.
    let mut tiny = PaneState::new(20.0).range(20.0, 200.0).snap(15.0);
    tiny.drag_to(8.0);
    assert!(!tiny.is_open());

    // Non-finite / non-positive thresholds disable snapping; empty detents clears.
    for bad in [0.0, -10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        p.set_snap(bad);
        assert_eq!(p.snap_threshold(), 0.0);
    }
    p.set_detents([]);
    assert!(p.snap_detents().is_empty());
}

#[test]
fn split_view_drag_snaps_to_default_and_arrow_steps_do_not() {
    struct S {
        sidebar: PaneState,
        fine_step: Option<f32>,
        changes: Vec<(f32, bool)>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> rune::El {
        let k = Kit::neutral(true);
        let mut split = SplitView::new(col().key("body").w_full().h_full())
            .sidebar(&s.sidebar, |s: &mut S| &mut s.sidebar, col().key("side"))
            .grip_tab_stop(true)
            .on_sidebar_width_change(|st: &mut S, w| {
                st.changes.push((w, st.sidebar.is_default()));
            })
            .reduced_motion(true);
        if let Some(fine) = s.fine_step {
            split = split.grip_step(fine, fine * 4.0);
        }
        split.build(&k)
    }

    let mut rt = Runtime::new(
        S {
            sidebar: PaneState::new(255.0).range(180.0, 450.0).snap(15.0),
            fine_step: None,
            changes: Vec::new(),
        },
        view,
        (900.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);

    // Drag to 262 (+7 pt, within 15 pt) stays snapped at 255 with is_default() true.
    let (gx, gy) = rt.find("sidebar-grip").expect("sidebar-grip");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx + 7.0, gy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(gx + 7.0, gy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sidebar.width(), 255.0);
    assert!(rt.state.sidebar.is_default());
    assert!(rt.state.changes.is_empty());

    // Drag to 280 (+25 pt, outside 15 pt) lands on 280 with is_default() false.
    let (gx, gy) = rt.find("sidebar-grip").expect("sidebar-grip");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx + 25.0, gy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(gx + 25.0, gy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sidebar.width(), 280.0);
    assert!(!rt.state.sidebar.is_default());
    assert_eq!(rt.state.changes.last().copied(), Some((280.0, false)));

    // Drag back to 262 (-18 pt from 280) snaps back to 255 and reports is_default() true.
    let (gx, gy) = rt.find("sidebar-grip").expect("sidebar-grip");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx - 18.0, gy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(gx - 18.0, gy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sidebar.width(), 255.0);
    assert!(rt.state.sidebar.is_default());
    assert_eq!(rt.state.changes.last().copied(), Some((255.0, true)));

    // Keyboard arrow step from 255 does not snap back (default 8 pt -> 263, 10 pt -> 265).
    rt.update(|_, tx| tx.focus("sidebar-grip", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.sidebar.width(), 263.0);
    assert!(!rt.state.sidebar.is_default());
    assert_eq!(rt.state.changes.last().copied(), Some((263.0, false)));

    rt.update(|s, tx| {
        s.sidebar.reset_width();
        s.fine_step = Some(10.0);
        tx.instant();
    });
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.sidebar.width(), 265.0);
    assert!(!rt.state.sidebar.is_default());
    assert_eq!(rt.state.changes.last().copied(), Some((265.0, false)));
}
