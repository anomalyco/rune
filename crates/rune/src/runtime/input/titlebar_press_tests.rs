#[test]
fn deferred_titlebar_press_machine_holds_until_threshold_and_arms_double_click() {
    use super::{DRAG_THRESHOLD, Event, Pair, Request, TitlebarPress, step};
    use crate::runtime::TitlebarAction;

    let collect = |state: &mut TitlebarPress, event: Event| -> Vec<Request> {
        step(state, event).into_iter().collect()
    };

    // 1. Press in deferred mode enters Holding with no action; motion inside threshold stays Holding.
    let mut state = TitlebarPress::Rest;
    let origin = (100.0, 20.0);
    assert!(collect(&mut state, Event::Region { now: 1.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert_eq!(state, TitlebarPress::Holding(Pair { at: 1.0, point: origin, touch: false }));
    for delta in [(0.0, 0.0), (7.9, 0.0), (-7.9, 7.9), (0.0, -7.9)] {
        let point = (origin.0 + delta.0, origin.1 + delta.1);
        assert!(collect(&mut state, Event::Move { point }).is_empty(), "inside threshold: {delta:?}");
        assert_eq!(state, TitlebarPress::Holding(Pair { at: 1.0, point: origin, touch: false }));
    }

    // 2. Motion reaching DRAG_THRESHOLD (8 pt) on any axis emits Drag once and keeps Pair armed
    //    (Chromium's WindowEventFilterLinux rule: double-click is judged by press time & distance).
    for delta in [(DRAG_THRESHOLD, 0.0), (-DRAG_THRESHOLD, 0.0), (0.0, DRAG_THRESHOLD), (0.0, -DRAG_THRESHOLD)] {
        let mut s = TitlebarPress::Rest;
        assert!(collect(&mut s, Event::Region { now: 1.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
        let moved = (origin.0 + delta.0, origin.1 + delta.1);
        assert_eq!(collect(&mut s, Event::Move { point: moved }), vec![Request::Action(TitlebarAction::Drag)], "at threshold: {delta:?}");
        assert_eq!(s, TitlebarPress::Armed(Pair { at: 1.0, point: origin, touch: false }));
        // Further motion and release emit nothing.
        assert!(collect(&mut s, Event::Move { point: (moved.0 + 20.0, moved.1) }).is_empty());
        assert!(collect(&mut s, Event::Release).is_empty());
        // A second press after double_click_interval (a real drag) starts a new Holding.
        assert!(collect(&mut s, Event::Region { now: 1.5, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
        assert_eq!(s, TitlebarPress::Holding(Pair { at: 1.5, point: origin, touch: false }));
    }
    // Slow-hand double-click: first press crosses threshold (Drag), second press within interval
    // and CLICK_SLOP still emits DoubleClick.
    state = TitlebarPress::Rest;
    assert!(collect(&mut state, Event::Region { now: 1.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert_eq!(
        collect(&mut state, Event::Move { point: (origin.0 + DRAG_THRESHOLD, origin.1) }),
        vec![Request::Action(TitlebarAction::Drag)],
    );
    assert!(collect(&mut state, Event::Leave).is_empty());
    assert_eq!(
        collect(&mut state, Event::Region { now: 1.15, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }),
        vec![Request::Action(TitlebarAction::DoubleClick)],
    );
    assert_eq!(state, TitlebarPress::Rest);

    // 3. Press -> release -> press (no motion): zero Drag, DoubleClick on second press.
    state = TitlebarPress::Rest;
    assert!(collect(&mut state, Event::Region { now: 1.8, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert!(collect(&mut state, Event::Release).is_empty());
    assert_eq!(state, TitlebarPress::Armed(Pair { at: 1.8, point: origin, touch: false }));
    assert_eq!(
        collect(&mut state, Event::Region { now: 1.9, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }),
        vec![Request::Action(TitlebarAction::DoubleClick)],
    );
    assert_eq!(state, TitlebarPress::Rest);

    // 4. Press -> small motion inside threshold -> release -> press: zero Drag, DoubleClick.
    state = TitlebarPress::Rest;
    assert!(collect(&mut state, Event::Region { now: 2.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert!(collect(&mut state, Event::Move { point: (origin.0 + 2.0, origin.1 - 1.0) }).is_empty());
    assert!(collect(&mut state, Event::Release).is_empty());
    assert_eq!(state, TitlebarPress::Armed(Pair { at: 2.0, point: origin, touch: false }));
    assert_eq!(
        collect(&mut state, Event::Region { now: 2.2, point: (origin.0 + 3.0, origin.1), interval: 0.3, defer: true, touch: false, double_click: true }),
        vec![Request::Action(TitlebarAction::DoubleClick)],
    );
    assert_eq!(state, TitlebarPress::Rest);
    // Motion after DoubleClick does not start a drag.
    assert!(collect(&mut state, Event::Move { point: (origin.0 + 40.0, origin.1) }).is_empty());

    // 5. Second press outside double-click interval starts a new Holding instead of DoubleClick.
    state = TitlebarPress::Rest;
    assert!(collect(&mut state, Event::Region { now: 3.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert!(collect(&mut state, Event::Release).is_empty());
    assert!(collect(&mut state, Event::Region { now: 3.4, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert_eq!(state, TitlebarPress::Holding(Pair { at: 3.4, point: origin, touch: false }));

    // 6. Second press outside CLICK_SLOP (4 pt) starts a new Holding instead of DoubleClick.
    state = TitlebarPress::Rest;
    assert!(collect(&mut state, Event::Region { now: 4.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert!(collect(&mut state, Event::Release).is_empty());
    let far = (origin.0 + 5.0, origin.1);
    assert!(collect(&mut state, Event::Region { now: 4.1, point: far, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert_eq!(state, TitlebarPress::Holding(Pair { at: 4.1, point: far, touch: false }));

    // 7. Press -> leave -> enter (move) -> press with NO release in between:
    //    leave ends the held drag wait (so motion after re-enter never fires Drag) while keeping
    //    the pair armed so the second press within interval and slop emits DoubleClick.
    state = TitlebarPress::Rest;
    assert!(collect(&mut state, Event::Region { now: 6.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert!(collect(&mut state, Event::Leave).is_empty());
    assert_eq!(state, TitlebarPress::Armed(Pair { at: 6.0, point: origin, touch: false }));
    assert!(collect(&mut state, Event::Move { point: (origin.0 + 30.0, origin.1) }).is_empty(), "leave ended drag wait");
    assert_eq!(
        collect(&mut state, Event::Region { now: 6.15, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }),
        vec![Request::Action(TitlebarAction::DoubleClick)],
    );
    assert_eq!(state, TitlebarPress::Rest);
    // Leave while already Armed preserves the armed pair too.
    assert!(collect(&mut state, Event::Region { now: 6.5, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert!(collect(&mut state, Event::Release).is_empty());
    assert!(collect(&mut state, Event::Leave).is_empty());
    assert_eq!(state, TitlebarPress::Armed(Pair { at: 6.5, point: origin, touch: false }));

    // 8. Clear, SecondaryDown, Resize, and OtherPress each cancel Holding.
    for cancel_event in [
        Event::Clear,
        Event::SecondaryDown { trigger: super::WindowMenuTrigger::None },
        Event::OtherPress,
        Event::Empty { now: 7.05, point: origin, interval: 0.3, band: false, touch: false },
    ] {
        let mut s = TitlebarPress::Rest;
        assert!(collect(&mut s, Event::Region { now: 7.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
        assert!(collect(&mut s, cancel_event).is_empty());
        assert_eq!(s, TitlebarPress::Rest);
        assert!(collect(&mut s, Event::Move { point: (origin.0 + 30.0, origin.1) }).is_empty());
    }
    state = TitlebarPress::Rest;
    assert!(collect(&mut state, Event::Region { now: 7.5, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert!(collect(&mut state, Event::SecondaryDown { trigger: super::WindowMenuTrigger::OnRelease }).is_empty());
    assert_eq!(state, TitlebarPress::SecondaryOnRegion(None));
    assert!(collect(&mut state, Event::Move { point: (origin.0 + 30.0, origin.1) }).is_empty());
    state = TitlebarPress::Rest;
    assert!(collect(&mut state, Event::Region { now: 7.75, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert_eq!(
        collect(&mut state, Event::SecondaryDown { trigger: super::WindowMenuTrigger::OnPress }),
        vec![Request::Menu],
    );
    assert_eq!(state, TitlebarPress::Rest);
    assert!(collect(&mut state, Event::Move { point: (origin.0 + 30.0, origin.1) }).is_empty());
    state = TitlebarPress::Rest;
    assert!(collect(&mut state, Event::Region { now: 8.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: true }).is_empty());
    assert_eq!(
        collect(&mut state, Event::Resize { edge: crate::ResizeEdge::North }),
        vec![Request::Resize(crate::ResizeEdge::North)],
    );
    assert_eq!(state, TitlebarPress::Rest);

    // 9. Immediate mode (macOS / Windows) still emits Drag on press and DoubleClick on second press.
    state = TitlebarPress::Rest;
    assert_eq!(
        collect(&mut state, Event::Region { now: 9.0, point: origin, interval: 0.3, defer: false, touch: false, double_click: true }),
        vec![Request::Action(TitlebarAction::Drag)],
    );
    assert_eq!(state, TitlebarPress::Armed(Pair { at: 9.0, point: origin, touch: false }));
    assert_eq!(
        collect(&mut state, Event::Region { now: 9.1, point: origin, interval: 0.3, defer: false, touch: false, double_click: true }),
        vec![Request::Action(TitlebarAction::DoubleClick)],
    );
    assert_eq!(state, TitlebarPress::Rest);
}

#[test]
fn deferred_window_drag_runtime_double_click_drag_leave_cancel_and_invariants() {
    use crate::el::{col, el, row};
    use crate::runtime::{Runtime, TitlebarAction};
    use crate::{Cx, El, Env};

    #[derive(Default)]
    struct State {
        button_clicks: u32,
        custom_doubles: u32,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(400.0, 200.0).child(
            row().key("bar").size(400.0, 40.0).window_drag()
                .child(el().key("btn").size(40.0, 40.0).on_press(|s: &mut State| s.button_clicks += 1))
                .child(
                    el().key("custom").size(80.0, 40.0).window_drag()
                        .on_double_press(|s: &mut State| s.custom_doubles += 1),
                ),
        )
    }

    // Platform default check: Linux/desktop Unix defers mouse drag; macOS and Windows stay immediate.
    let expected_default = cfg!(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")));
    assert_eq!(super::DEFER_MOUSE_DRAG, expected_default);

    // 1. Deferred mode (Linux): stationary double-click on bare .window_drag() emits DoubleClick with zero Drag.
    let mut rt = Runtime::new(State::default(), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.double_click_interval = 0.3;
    rt.host.titlebar.defer_drag_override = Some(true);
    rt.frame(0.0);

    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), None, "deferred press must not start move at once");
    rt.pointer_move(253.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), None, "drift inside 8 pt threshold stays a click");
    rt.pointer_up(253.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), None);

    rt.frame.test_clock_mut().unwrap().seek(0.15);
    rt.pointer_down(252.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick));
    rt.pointer_move(280.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), None, "moving after DoubleClick must not also emit Drag");
    rt.pointer_up(280.0, 20.0);

    // 2. Deferred mode drag: crossing 8 pt emits Drag once and observe_pointer reports a redraw.
    rt.frame.test_clock_mut().unwrap().seek(1.0);
    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), None);
    assert!(!rt.observe_pointer(257.0, 20.0), "still inside 8 pt threshold");
    assert_eq!(rt.take_titlebar_action(), None);
    assert!(rt.observe_pointer(258.0, 20.0), "crossing 8 pt threshold must wake host to take Drag");
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag));
    rt.pointer_move(280.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), None, "Drag is emitted once");
    rt.pointer_up(280.0, 20.0);

    // 3. Press -> leave -> enter -> press with NO release in between (compositor grab trace):
    //    leave ends the drag wait (so re-entering and moving does not drag), while keeping the
    //    armed pair so a second press within double-click time and slop emits DoubleClick.
    rt.frame.test_clock_mut().unwrap().seek(2.0);
    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), None);
    rt.pointer_leave();
    rt.pointer_move(280.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), None, "leave while holding cancels pending drag");
    rt.frame.test_clock_mut().unwrap().seek(2.15);
    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick), "press -> leave -> enter -> press double-clicks");
    rt.pointer_up(250.0, 20.0);

    // 3b. Press -> release -> press (zero motion) emits zero Drag and DoubleClick on second press.
    rt.frame.test_clock_mut().unwrap().seek(2.5);
    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), None);
    rt.pointer_up(250.0, 20.0);
    rt.frame.test_clock_mut().unwrap().seek(2.6);
    rt.pointer_down(250.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick));
    rt.pointer_up(250.0, 20.0);

    // 3c. Slow-hand drag past 8 pt followed quickly by a second press at the same local point
    //     still double-clicks (Chromium's WindowEventFilterLinux rule); a later press after the
    //     double-click interval does not.
    rt.frame.test_clock_mut().unwrap().seek(4.0);
    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    rt.pointer_move(258.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag));
    rt.pointer_leave();
    rt.frame.test_clock_mut().unwrap().seek(4.15);
    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick));
    rt.pointer_up(250.0, 20.0);

    // 4. Cancel (focus loss) between clicks cancels armed double-click.
    rt.frame.test_clock_mut().unwrap().seek(5.0);
    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    rt.pointer_up(250.0, 20.0);
    rt.cancel_pointer();
    rt.frame.test_clock_mut().unwrap().seek(5.1);
    rt.pointer_down(250.0, 20.0);
    assert_eq!(rt.take_titlebar_action(), None, "cancel clears armed double-click");
    rt.pointer_up(250.0, 20.0);

    // 5. Titlebar buttons and .window_drag() regions with their own on_double_press stay unchanged
    //    in both deferred (Linux) and immediate (macOS/Windows) modes.
    for defer in [true, false] {
        let mut rt = Runtime::new(State::default(), view, (400.0, 200.0), Env::new(true, 1.0));
        rt.frame.set_test_clock(crate::ManualClock::new(60.0));
        rt.double_click_interval = 0.3;
        rt.host.titlebar.defer_drag_override = Some(defer);
        rt.frame(0.0);

        // Button inside titlebar.
        rt.pointer_move(20.0, 20.0);
        rt.pointer_down(20.0, 20.0);
        assert_eq!(rt.take_titlebar_action(), None);
        rt.pointer_up(20.0, 20.0);
        rt.frame(0.016);
        assert_eq!(rt.state.button_clicks, 1, "defer={defer}: titlebar button clicks");

        // .window_drag() region with its own on_double_press handler.
        rt.pointer_move(80.0, 20.0);
        rt.pointer_down(80.0, 20.0);
        assert_eq!(rt.take_titlebar_action(), None);
        rt.pointer_up(80.0, 20.0);
        rt.frame.test_clock_mut().unwrap().seek(0.1);
        rt.pointer_down(80.0, 20.0);
        assert_eq!(rt.take_titlebar_action(), None);
        rt.pointer_up(80.0, 20.0);
        rt.frame(0.116);
        assert_eq!(rt.state.custom_doubles, 1, "defer={defer}: custom on_double_press fires");

        // Touch on bare .window_drag() keeps its own WindowDragPending / TOUCH_SLOP / long-press path.
        use crate::runtime::TouchPhase;
        rt.frame.test_clock_mut().unwrap().seek(1.0);
        rt.touch(1, TouchPhase::Started, 250.0, 20.0, 1.0);
        assert_eq!(rt.take_titlebar_action(), None);
        rt.touch(1, TouchPhase::Ended, 250.0, 20.0, 1.05);
        rt.frame.test_clock_mut().unwrap().seek(1.15);
        rt.touch(2, TouchPhase::Started, 250.0, 20.0, 1.15);
        assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick), "defer={defer}: touch double-tap");
        rt.touch(2, TouchPhase::Ended, 250.0, 20.0, 1.2);

        rt.frame.test_clock_mut().unwrap().seek(2.0);
        rt.touch(3, TouchPhase::Started, 250.0, 20.0, 2.0);
        rt.touch(3, TouchPhase::Moved, 260.0, 20.0, 2.02);
        assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag), "defer={defer}: touch drag");
        rt.touch(3, TouchPhase::Ended, 260.0, 20.0, 2.05);
    }

    // 6. Windows caption hit-test remains HTCAPTION for bare drag regions and HTCLIENT for buttons.
    #[cfg(target_os = "windows")]
    {
        let mut rt = Runtime::new(State::default(), view, (400.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let hits = rt.core().window_drag_hits();
        assert_eq!(super::drag_hit_at(&hits, 250.0, 20.0), super::DragHitKind::Caption { double_click: true }, "bare drag region stays HTCAPTION on Windows");
        assert_eq!(super::drag_hit_at(&hits, 20.0, 20.0), super::DragHitKind::Client, "titlebar button stays HTCLIENT on Windows");
        assert_eq!(super::drag_hit_at(&hits, 80.0, 20.0), super::DragHitKind::Client, "custom on_double_press region stays HTCLIENT on Windows");
    }
}

/// Rune's own frame on Linux (`titlebar::linux`): its buttons and resize edges are elements, so a
/// run without a window presses them as the pointer does, on every platform.
mod linux_frame {
    use crate::el::el;
    use crate::runtime::Runtime;
    use crate::titlebar::linux::{ButtonLayout, Sides, WindowState};
    use crate::titlebar::{BUTTONS_KEY, Caption, EDGES_KEY};
    use crate::{Cursor, Cx, El, Env, ResizeEdge};

    const FLOATING: WindowState = WindowState { maximized: false, full_screen: false, resizable: true, minimizable: true, maximizable: true, tiled: Sides::NONE };

    #[derive(Default)]
    struct State {
        presses: usize,
        modal: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let sheet = s.modal.then(|| el().key("sheet").size(120.0, 80.0).modal(true, |s: &mut State| s.modal = false));
        el().key("root").w_full().h_full().on_press(|s: &mut State| s.presses += 1).children(sheet)
    }

    /// The frame's caption for a desktop `layout` in an app that reads left to right.
    fn caption(layout: &str, window: WindowState) -> Caption {
        let layout = ButtonLayout::parse(layout);
        Caption { mirrored: layout.leading, ..Caption::own_frame(44.0, layout, window) }
    }

    fn rig(caption: Caption) -> Runtime<State> {
        let mut rt = Runtime::new(State::default(), view, (400.0, 300.0), Env::new(true, 1.0));
        rt.set_caption(Some(caption));
        rt.frame(0.0);
        rt
    }

    fn drawn(rt: &Runtime<State>, key: &str) -> Option<[f32; 4]> {
        rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).map(|i| rt.drawn_box(i))
    }

    fn near(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3)
    }

    fn click(rt: &mut Runtime<State>, (x, y): (f32, f32), at: f64) {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(at);
    }

    fn centre([x0, y0, x1, y1]: [f32; 4]) -> (f32, f32) {
        ((x0 + x1) / 2.0, (y0 + y1) / 2.0)
    }

    #[test]
    fn the_buttons_the_layout_names_sit_at_its_side_in_the_band() {
        // GNOME's default: close alone, a 24 pt circle in the band's middle, 12 pt from the edge.
        let close = caption("appmenu:close", FLOATING);
        let rt = rig(close);
        let bar = drawn(&rt, BUTTONS_KEY).expect("the buttons' row");
        assert!(near(bar, [400.0 - close.width(1.0), 0.0, 400.0, 44.0]), "{bar:?}");
        let button = drawn(&rt, "rune-caption-close").expect("close");
        assert!(near(button, [364.0, 10.0, 388.0, 34.0]), "{button:?}");
        assert!(drawn(&rt, "rune-caption-minimize").is_none() && drawn(&rt, "rune-caption-maximize").is_none());

        // All three at the left, close nearest the window's edge.
        let left = caption("close,minimize,maximize:appmenu", FLOATING);
        let rt = rig(left);
        let bar = drawn(&rt, BUTTONS_KEY).expect("the buttons' row");
        assert!(near(bar, [0.0, 0.0, left.width(1.0), 44.0]), "{bar:?}");
        let lefts: Vec<f32> = ["rune-caption-close", "rune-caption-minimize", "rune-caption-maximize"]
            .iter().map(|key| drawn(&rt, key).expect("a button")[0]).collect();
        assert!(near([lefts[0], lefts[1], lefts[2], 0.0], [12.0, 49.0, 86.0, 0.0]), "{lefts:?}");

        // Full screen draws none, and a layout that names none neither.
        let full = rig(caption("appmenu:close", WindowState { full_screen: true, ..FLOATING }));
        assert!(drawn(&full, BUTTONS_KEY).is_none() && drawn(&full, EDGES_KEY).is_none());
        assert!(drawn(&rig(caption("appmenu:", FLOATING)), BUTTONS_KEY).is_none());
    }

    #[test]
    fn the_band_inside_the_edges_resizes_the_window_and_the_rest_is_the_views() {
        use ResizeEdge::{East, North, NorthEast, NorthWest, South, SouthEast, SouthWest, West};
        let mut rt = rig(caption("appmenu:close", FLOATING));
        let cases = [
            ((200.0, 2.0), North, Cursor::ResizeNs),
            ((200.0, 297.0), South, Cursor::ResizeNs),
            ((2.0, 150.0), West, Cursor::ResizeEw),
            ((397.0, 150.0), East, Cursor::ResizeEw),
            ((2.0, 2.0), NorthWest, Cursor::ResizeNwse),
            // Along a side, within 16 pt of its corner.
            ((10.0, 2.0), NorthWest, Cursor::ResizeNwse),
            ((2.0, 10.0), NorthWest, Cursor::ResizeNwse),
            ((390.0, 3.0), NorthEast, Cursor::ResizeNesw),
            ((397.0, 12.0), NorthEast, Cursor::ResizeNesw),
            ((3.0, 290.0), SouthWest, Cursor::ResizeNesw),
            ((397.0, 297.0), SouthEast, Cursor::ResizeNwse),
        ];
        for ((x, y), edge, cursor) in cases {
            rt.pointer_move(x, y);
            assert_eq!(rt.cursor(), cursor, "at {x}, {y}");
            rt.pointer_down(x, y);
            assert_eq!(rt.take_resize_action(), Some(edge), "at {x}, {y}");
            rt.pointer_up(x, y);
        }
        rt.frame(0.1);
        assert_eq!(rt.state.presses, 0, "a press on the band never reaches the view");

        // Past the band's 5 pt, and 16 pt in from a corner, the view has the press.
        for (i, at) in [(200.0, 150.0), (200.0, 6.0), (20.0, 20.0)].into_iter().enumerate() {
            rt.pointer_down(at.0, at.1);
            assert_eq!(rt.take_resize_action(), None, "at {at:?}");
            rt.pointer_up(at.0, at.1);
            rt.frame(0.2 + i as f64 / 10.0);
            assert_eq!(rt.state.presses, i + 1, "at {at:?}");
        }

        // A maximized window, and one that can't be resized, have no band.
        for window in [WindowState { maximized: true, ..FLOATING }, WindowState { resizable: false, ..FLOATING }] {
            let mut rt = rig(caption("appmenu:close", window));
            assert!(drawn(&rt, EDGES_KEY).is_none(), "{window:?}");
            rt.pointer_down(200.0, 2.0);
            assert_eq!(rt.take_resize_action(), None, "{window:?}");
        }
    }

    #[test]
    fn a_window_tiled_to_the_left_half_resizes_from_its_free_side_only() {
        use ResizeEdge::East;
        // Tiled on its top, left and bottom: the right side is the one a neighbour shares.
        let tiled = Sides { right: false, ..Sides::ALL };
        let mut rt = rig(caption("appmenu:close", WindowState { tiled, ..FLOATING }));
        // The free side's band runs the window's whole height: its corners have no arms.
        for at in [(397.0, 150.0), (397.0, 2.0), (397.0, 297.0)] {
            rt.pointer_move(at.0, at.1);
            assert_eq!(rt.cursor(), Cursor::ResizeEw, "at {at:?}");
            rt.pointer_down(at.0, at.1);
            assert_eq!(rt.take_resize_action(), Some(East), "at {at:?}");
            rt.pointer_up(at.0, at.1);
        }
        // The tiled sides are the view's again.
        for (i, at) in [(200.0, 2.0), (2.0, 150.0), (200.0, 297.0), (2.0, 2.0)].into_iter().enumerate() {
            rt.pointer_down(at.0, at.1);
            assert_eq!(rt.take_resize_action(), None, "at {at:?}");
            rt.pointer_up(at.0, at.1);
            rt.frame(0.1 + i as f64 / 10.0);
            assert_eq!(rt.state.presses, i + 1, "at {at:?}");
        }
    }

    #[test]
    fn the_pointer_presses_the_buttons_and_a_modal_leaves_the_frame_in_reach() {
        let mut rt = rig(caption("appmenu:minimize,maximize,close", FLOATING));
        let maximize = centre(drawn(&rt, "rune-caption-maximize").expect("maximize"));
        click(&mut rt, maximize, 0.1);
        assert!(rt.take_toggle_maximized(), "a press on Maximize asks the window to maximize");
        assert_eq!(rt.state.presses, 0, "the view under the button saw nothing");

        // The frame is the window's, not the view's: a modal in the view blocks neither.
        rt.update(|s, _| s.modal = true);
        rt.frame(0.2);
        rt.pointer_down(200.0, 2.0);
        assert_eq!(rt.take_resize_action(), Some(ResizeEdge::North));
        rt.pointer_up(200.0, 2.0);
        click(&mut rt, maximize, 0.3);
        assert!(rt.take_toggle_maximized());
        assert!(rt.state.modal, "neither press was one outside the modal");
    }
    #[test]
    fn server_resize_edges_resize_all_sides_and_corners_without_blocking_interior() {
        use crate::titlebar::{FRAME_KEY, SERVER_EDGES_KEY};
        use ResizeEdge::{East, North, NorthEast, NorthWest, South, SouthEast, SouthWest, West};

        let mut rt = Runtime::new(State::default(), view, (400.0, 300.0), Env::new(true, 1.0));
        rt.set_server_resize_edges(Some(Sides::ALL));
        rt.frame(0.0);

        assert!(drawn(&rt, FRAME_KEY).is_some());
        assert!(drawn(&rt, SERVER_EDGES_KEY).is_some());
        assert!(drawn(&rt, BUTTONS_KEY).is_none(), "DecorationMode::Server draws no caption buttons");

        let cases = [
            ((200.0, 2.0), North, Cursor::ResizeNs),
            ((200.0, 297.0), South, Cursor::ResizeNs),
            ((2.0, 150.0), West, Cursor::ResizeEw),
            ((397.0, 150.0), East, Cursor::ResizeEw),
            ((2.0, 2.0), NorthWest, Cursor::ResizeNwse),
            ((10.0, 2.0), NorthWest, Cursor::ResizeNwse),
            ((390.0, 3.0), NorthEast, Cursor::ResizeNesw),
            ((3.0, 290.0), SouthWest, Cursor::ResizeNesw),
            ((397.0, 297.0), SouthEast, Cursor::ResizeNwse),
        ];
        for ((x, y), edge, cursor) in cases {
            rt.pointer_move(x, y);
            assert_eq!(rt.cursor(), cursor, "at {x}, {y}");
            rt.pointer_down(x, y);
            assert_eq!(rt.take_resize_action(), Some(edge), "at {x}, {y}");
            rt.pointer_up(x, y);
        }
        rt.frame(0.1);
        assert_eq!(rt.state.presses, 0, "edge presses must not leak to the view");

        // Interior points pass through to the view.
        rt.pointer_down(200.0, 150.0);
        assert_eq!(rt.take_resize_action(), None);
        rt.pointer_up(200.0, 150.0);
        rt.frame(0.2);
        assert_eq!(rt.state.presses, 1);

        // Suppressing edges (full screen / maximized / non-resizable) drops SERVER_EDGES_KEY
        // while keeping FRAME_KEY so view node paths remain stable.
        let root_path_before = rt.tree.nodes[rt.core().tree.app_root()].path.clone();
        rt.set_server_resize_edges(Some(Sides::NONE));
        rt.frame(0.3);
        assert!(drawn(&rt, FRAME_KEY).is_some());
        assert!(drawn(&rt, SERVER_EDGES_KEY).is_none());
        assert_eq!(rt.tree.nodes[rt.core().tree.app_root()].path, root_path_before);
        rt.pointer_down(200.0, 2.0);
        assert_eq!(rt.take_resize_action(), None);
        rt.pointer_up(200.0, 2.0);
        rt.frame(0.4);
        assert_eq!(rt.state.presses, 2, "suppressed edge lets press reach the view");
    }

    #[test]
    fn server_resize_edges_stay_outside_modal_scope_so_presses_dismiss_open_modals() {
        let mut rt = Runtime::new(State { presses: 0, modal: true }, view, (400.0, 300.0), Env::new(true, 1.0));
        rt.set_server_resize_edges(Some(Sides::ALL));
        rt.frame(0.0);

        // Hovering a server resize edge while a modal is open does not show a resize cursor.
        rt.pointer_move(200.0, 2.0);
        assert_eq!(rt.cursor(), Cursor::Default);

        // Pressing a server resize edge outside the modal dismisses the modal instead of resizing.
        rt.pointer_down(200.0, 2.0);
        assert_eq!(rt.take_resize_action(), None, "press over open modal must not start resize");
        rt.pointer_up(200.0, 2.0);
        rt.frame(0.1);
        assert!(!rt.state.modal, "press on server resize band must dismiss the open modal");

        // Once the modal is closed, the same band resumes resizing.
        rt.pointer_move(200.0, 2.0);
        assert_eq!(rt.cursor(), Cursor::ResizeNs);
        rt.pointer_down(200.0, 2.0);
        assert_eq!(rt.take_resize_action(), Some(ResizeEdge::North));
        rt.pointer_up(200.0, 2.0);
    }

    #[test]
    fn linux_own_frame_secondary_click_on_drag_region_respects_wm_window_menu_trigger() {
        use crate::runtime::{WindowMenu, WindowMenuTrigger};

        fn drag_view(_: &(), _: &mut Cx<()>) -> El {
            el().key("root").w_full().h_full().child(el().key("bar").w_full().h(44.0).window_drag())
        }

        let cap = caption("appmenu:minimize,maximize,close", FLOATING);

        // X11 WM without _GTK_SHOW_WINDOW_MENU (or Wayland with window_menu == Some(false)):
        // explicit WindowMenuTrigger::None must not fall back to Windows' OnRelease trigger.
        let mut none_rt = Runtime::new((), drag_view, (400.0, 300.0), Env::new(true, 1.0));
        none_rt.set_caption(Some(cap));
        none_rt.set_window_menu_trigger(WindowMenuTrigger::None);
        none_rt.frame(0.0);
        none_rt.secondary_down(120.0, 20.0);
        assert_eq!(none_rt.take_window_menu(), None);
        none_rt.secondary_up(120.0, 20.0);
        assert_eq!(none_rt.take_window_menu(), None);

        // X11 WM advertising _GTK_SHOW_WINDOW_MENU: opens on secondary release.
        let mut x11_rt = Runtime::new((), drag_view, (400.0, 300.0), Env::new(true, 1.0));
        x11_rt.set_caption(Some(cap));
        x11_rt.set_window_menu_trigger(WindowMenuTrigger::OnRelease);
        x11_rt.frame(0.0);
        x11_rt.secondary_down(120.0, 20.0);
        assert_eq!(x11_rt.take_window_menu(), None, "X11 waits for release to clear implicit grab");
        x11_rt.secondary_up(120.0, 20.0);
        assert_eq!(x11_rt.take_window_menu(), Some(WindowMenu::Pointer));

        // Wayland compositor: opens on secondary press while button serial is live.
        let mut wl_rt = Runtime::new((), drag_view, (400.0, 300.0), Env::new(true, 1.0));
        wl_rt.set_caption(Some(cap));
        wl_rt.set_window_menu_trigger(WindowMenuTrigger::OnPress);
        wl_rt.frame(0.0);
        wl_rt.secondary_down(120.0, 20.0);
        assert_eq!(wl_rt.take_window_menu(), Some(WindowMenu::Pointer));
        wl_rt.secondary_up(120.0, 20.0);
        assert_eq!(wl_rt.take_window_menu(), None);
    }
}

#[test]
fn window_drag_only_never_double_clicks_preserves_drag_touch_menu_and_packing() {
    use super::{DRAG_THRESHOLD, Event, Pair, Request, TitlebarPress, WindowMenu, WindowMenuTrigger, step};
    use crate::el::{WindowDrag, col, el, row};
    use crate::runtime::{Runtime, TitlebarAction, TouchPhase};
    use crate::{Cx, El, Env, ResizeEdge};

    let collect = |state: &mut TitlebarPress, event: Event| -> Vec<Request> {
        step(state, event).into_iter().collect()
    };
    let origin = (100.0, 20.0);

    // 1. Pure machine: immediate double-press on DragOnly emits [Drag, Drag] and never arms Pair.
    let mut state = TitlebarPress::Rest;
    assert_eq!(
        collect(&mut state, Event::Region { now: 1.0, point: origin, interval: 0.3, defer: false, touch: false, double_click: false }),
        vec![Request::Action(TitlebarAction::Drag)],
    );
    assert_eq!(state, TitlebarPress::Rest);
    assert_eq!(
        collect(&mut state, Event::Region { now: 1.1, point: origin, interval: 0.3, defer: false, touch: false, double_click: false }),
        vec![Request::Action(TitlebarAction::Drag)],
    );
    assert_eq!(state, TitlebarPress::Rest);

    // 2. Pure machine: deferred stationary double-press emits [None, None], drag >= 8 pt emits Drag
    //    and returns to Rest, and cancel events clear HoldingDragOnly.
    assert!(collect(&mut state, Event::Region { now: 2.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: false }).is_empty());
    assert_eq!(state, TitlebarPress::HoldingDragOnly(origin));
    assert!(collect(&mut state, Event::Move { point: (origin.0 + 7.9, origin.1) }).is_empty());
    assert!(collect(&mut state, Event::Release).is_empty());
    assert_eq!(state, TitlebarPress::Rest);
    assert!(collect(&mut state, Event::Region { now: 2.1, point: origin, interval: 0.3, defer: true, touch: false, double_click: false }).is_empty());
    assert_eq!(state, TitlebarPress::HoldingDragOnly(origin));
    assert_eq!(
        collect(&mut state, Event::Move { point: (origin.0 + DRAG_THRESHOLD, origin.1) }),
        vec![Request::Action(TitlebarAction::Drag)],
    );
    assert_eq!(state, TitlebarPress::Rest);
    for cancel in [Event::Leave, Event::OtherPress, Event::Clear, Event::SecondaryDown { trigger: WindowMenuTrigger::None }] {
        let mut s = TitlebarPress::Rest;
        assert!(collect(&mut s, Event::Region { now: 3.0, point: origin, interval: 0.3, defer: true, touch: false, double_click: false }).is_empty());
        assert!(collect(&mut s, cancel).is_empty());
        assert_eq!(s, TitlebarPress::Rest);
    }

    // 3. Pure machine: cross-region Drag -> DragOnly and DragOnly -> Drag NEVER pair into DoubleClick.
    for defer in [false, true] {
        // Drag -> DragOnly (disarms prior Pair).
        let mut s = TitlebarPress::Rest;
        let _ = collect(&mut s, Event::Region { now: 4.0, point: origin, interval: 0.3, defer, touch: false, double_click: true });
        if defer { let _ = collect(&mut s, Event::Release); }
        assert_eq!(s, TitlebarPress::Armed(Pair { at: 4.0, point: origin, touch: false }));
        let second = collect(&mut s, Event::Region { now: 4.1, point: origin, interval: 0.3, defer, touch: false, double_click: false });
        assert_eq!(second, if defer { vec![] } else { vec![Request::Action(TitlebarAction::Drag)] });
        if defer { let _ = collect(&mut s, Event::Release); }
        assert_eq!(s, TitlebarPress::Rest);

        // DragOnly -> Drag (no Pair was armed).
        let _ = collect(&mut s, Event::Region { now: 5.0, point: origin, interval: 0.3, defer, touch: false, double_click: false });
        if defer { let _ = collect(&mut s, Event::Release); }
        let next = collect(&mut s, Event::Region { now: 5.1, point: origin, interval: 0.3, defer, touch: false, double_click: true });
        assert_eq!(next, if defer { vec![] } else { vec![Request::Action(TitlebarAction::Drag)] });
    }

    // 4. Runtime end-to-end: immediate, deferred, cross-region, touch, secondary menu, and controls.
    #[derive(Default)]
    struct S { clicks: usize }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(400.0, 120.0)
            .child(
                row().key("bar").size(400.0, 44.0)
                    .child(
                        row().key("only").size(200.0, 44.0).window_drag_only()
                            .child(el().key("btn").size(40.0, 44.0).on_press(|s: &mut S| s.clicks += 1))
                            .child(el().key("nodrag").size(40.0, 44.0).no_window_drag()),
                    )
                    .child(el().key("normal").size(200.0, 44.0).window_drag()),
            )
    }

    for defer in [false, true] {
        let mut rt = Runtime::new(S::default(), view, (400.0, 120.0), Env::new(true, 1.0));
        rt.frame.set_test_clock(crate::ManualClock::new(60.0));
        rt.double_click_interval = 0.5;
        rt.core_mut().set_defer_titlebar_drag(defer);
        rt.frame(0.0);

        // Double-press on .window_drag_only() [80..200]: [Drag, Drag] immediate, [None, None] deferred.
        rt.pointer_down(140.0, 22.0);
        let a1 = rt.take_titlebar_action();
        rt.pointer_up(140.0, 22.0);
        rt.frame.test_clock_mut().unwrap().seek(0.1);
        rt.pointer_down(140.0, 22.0);
        let a2 = rt.take_titlebar_action();
        rt.pointer_up(140.0, 22.0);
        let expected = if defer { [None, None] } else { [Some(TitlebarAction::Drag), Some(TitlebarAction::Drag)] };
        assert_eq!([a1, a2], expected, "defer={defer}: double-press on window_drag_only");

        // Deferred drag past 8 pt emits Drag and does not arm a future DoubleClick.
        if defer {
            rt.frame.test_clock_mut().unwrap().seek(1.0);
            rt.pointer_down(140.0, 22.0);
            assert_eq!(rt.take_titlebar_action(), None);
            rt.pointer_move(147.0, 22.0);
            assert_eq!(rt.take_titlebar_action(), None);
            rt.pointer_move(148.0, 22.0);
            assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag));
            rt.pointer_up(148.0, 22.0);
            rt.frame.test_clock_mut().unwrap().seek(1.1);
            rt.pointer_down(140.0, 22.0);
            assert_eq!(rt.take_titlebar_action(), None);
            rt.pointer_up(140.0, 22.0);
        }

        // Cross-region DragOnly (199, 22) -> Drag (201, 22) and Drag (201, 22) -> DragOnly (199, 22)
        // are within 2 pt (< CLICK_SLOP) and 0.1 s (< interval) and must NEVER emit DoubleClick.
        rt.frame.test_clock_mut().unwrap().seek(2.0);
        rt.pointer_down(199.0, 22.0);
        let _ = rt.take_titlebar_action();
        rt.pointer_up(199.0, 22.0);
        rt.frame.test_clock_mut().unwrap().seek(2.1);
        rt.pointer_down(201.0, 22.0);
        assert_ne!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick), "defer={defer}: DragOnly -> Drag");
        rt.pointer_up(201.0, 22.0);
        rt.frame.test_clock_mut().unwrap().seek(2.2);
        rt.pointer_down(199.0, 22.0);
        assert_ne!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick), "defer={defer}: Drag -> DragOnly");
        rt.pointer_up(199.0, 22.0);

        // Interactive child [0..40] and .no_window_drag() [40..80] inside .window_drag_only() keep presses.
        rt.frame.test_clock_mut().unwrap().seek(3.0);
        rt.pointer_down(20.0, 22.0);
        assert_eq!(rt.take_titlebar_action(), None);
        rt.pointer_up(20.0, 22.0);
        rt.frame(3.016);
        assert_eq!(rt.state.clicks, 1, "defer={defer}: button inside window_drag_only clicks");
        rt.pointer_down(60.0, 22.0);
        assert_eq!(rt.take_titlebar_action(), None, "defer={defer}: no_window_drag inside window_drag_only");
        rt.pointer_up(60.0, 22.0);

        // Touch on .window_drag_only(): double-tap emits nothing, drag past TOUCH_SLOP emits Drag,
        // and long-press opens the window menu.
        rt.set_window_menu_trigger(WindowMenuTrigger::OnRelease);
        rt.frame.test_clock_mut().unwrap().seek(4.0);
        rt.touch(1, TouchPhase::Started, 140.0, 22.0, 4.0);
        assert_eq!(rt.take_titlebar_action(), None);
        rt.touch(1, TouchPhase::Ended, 140.0, 22.0, 4.05);
        rt.frame.test_clock_mut().unwrap().seek(4.15);
        rt.touch(2, TouchPhase::Started, 140.0, 22.0, 4.15);
        assert_eq!(rt.take_titlebar_action(), None, "defer={defer}: touch double-tap on window_drag_only");
        rt.touch(2, TouchPhase::Ended, 140.0, 22.0, 4.2);

        rt.frame.test_clock_mut().unwrap().seek(5.0);
        rt.touch(3, TouchPhase::Started, 140.0, 22.0, 5.0);
        rt.touch(3, TouchPhase::Moved, 155.0, 22.0, 5.02);
        assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag), "defer={defer}: touch drag past slop");
        rt.touch(3, TouchPhase::Ended, 155.0, 22.0, 5.05);

        rt.frame.test_clock_mut().unwrap().seek(6.0);
        rt.touch(4, TouchPhase::Started, 140.0, 22.0, 6.0);
        rt.frame.test_clock_mut().unwrap().seek(6.55);
        rt.frame(6.55);
        assert_eq!(rt.take_window_menu(), Some(WindowMenu::Pointer), "defer={defer}: touch long-press menu");
        rt.touch(4, TouchPhase::Ended, 140.0, 22.0, 6.6);

        // Secondary right-click opens window menu on .window_drag_only() for both triggers.
        for trigger in [WindowMenuTrigger::OnPress, WindowMenuTrigger::OnRelease] {
            rt.set_window_menu_trigger(trigger);
            rt.secondary_down(140.0, 22.0);
            let on_down = rt.take_window_menu();
            rt.secondary_up(140.0, 22.0);
            let on_up = rt.take_window_menu();
            assert_eq!(
                (on_down, on_up),
                match trigger {
                    WindowMenuTrigger::OnPress => (Some(WindowMenu::Pointer), None),
                    WindowMenuTrigger::OnRelease => (None, Some(WindowMenu::Pointer)),
                    WindowMenuTrigger::None => unreachable!(),
                },
                "defer={defer} trigger={trigger:?}: secondary menu on window_drag_only",
            );
        }
    }

    // 5. Packing & struct size invariants: zero ElCold allocation on Drag/NoDrag, round-trip overwrites,
    //    and strict El/Node/NodeCold/WindowDrag sizes.
    assert!(el().window_drag().cold.is_empty(), "window_drag must not allocate ElCold");
    assert!(el().no_window_drag().cold.is_empty(), "no_window_drag must not allocate ElCold");
    assert_eq!(el().window_drag_only().window_drag_mode(), WindowDrag::DragOnly);
    assert_eq!(el().window_drag_only().window_drag().window_drag_mode(), WindowDrag::Drag);
    assert_eq!(el().window_drag_only().no_window_drag().window_drag_mode(), WindowDrag::NoDrag);
    assert_eq!(el().window_drag_only().window_resize(ResizeEdge::SouthEast).window_drag_mode(), WindowDrag::Resize(ResizeEdge::SouthEast));
    assert_eq!(el().window_resize(ResizeEdge::North).window_drag_only().window_drag_mode(), WindowDrag::DragOnly);
    assert_eq!(std::mem::size_of::<WindowDrag>(), 1);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
        assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136, "Node must remain strictly 136 bytes");
        assert!(std::mem::size_of::<crate::runtime::types::NodeCold>() <= 160, "NodeCold must remain <= 160 bytes");
    }
}

#[test]
fn window_drag_thresholded_stays_client_on_win32_and_preserves_drag_double_click_menu_and_packing() {
    use super::{DRAG_THRESHOLD, WindowMenu, WindowMenuTrigger};
    use crate::el::{WindowDrag, col, el, row};
    use crate::runtime::{Runtime, TitlebarAction, TouchPhase};
    use crate::{Cx, El, Env, ResizeEdge};

    #[derive(Default)]
    struct S { clicks: usize, ctx_clicks: usize }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(400.0, 120.0).child(
            row().key("bar").size(400.0, 44.0)
                .child(
                    row().key("thresh").size(240.0, 44.0).window_drag_thresholded()
                        .child(el().key("btn").size(40.0, 44.0).on_press(|s: &mut S| s.clicks += 1))
                        .child(el().key("nodrag").size(40.0, 44.0).no_window_drag())
                        .child(el().key("ctx").size(40.0, 44.0).on_secondary_press(|s: &mut S, _, _| s.ctx_clicks += 1))
                        .child(el().key("only").size(40.0, 44.0).window_drag_only()),
                )
                .child(el().key("normal").size(160.0, 44.0).window_drag()),
        )
    }

    for defer in [false, true] {
        let mut rt = Runtime::new(S::default(), view, (400.0, 120.0), Env::new(true, 1.0));
        rt.frame.set_test_clock(crate::ManualClock::new(60.0));
        rt.double_click_interval = 0.5;
        rt.core_mut().set_defer_titlebar_drag(defer);
        rt.frame(0.0);

        // 1. Double-press on bare .window_drag_thresholded() [160..240] emits DoubleClick.
        rt.pointer_down(200.0, 22.0);
        let a1 = rt.take_titlebar_action();
        rt.pointer_up(200.0, 22.0);
        rt.frame.test_clock_mut().unwrap().seek(0.1);
        rt.pointer_down(200.0, 22.0);
        let a2 = rt.take_titlebar_action();
        rt.pointer_up(200.0, 22.0);
        let expected = if defer { [None, Some(TitlebarAction::DoubleClick)] } else { [Some(TitlebarAction::Drag), Some(TitlebarAction::DoubleClick)] };
        assert_eq!([a1, a2], expected, "defer={defer}: double-press on window_drag_thresholded");

        // 2. Deferred drag waits until pointer travel reaches DRAG_THRESHOLD (8 pt).
        if defer {
            rt.frame.test_clock_mut().unwrap().seek(1.0);
            rt.pointer_down(200.0, 22.0);
            assert_eq!(rt.take_titlebar_action(), None);
            rt.pointer_move(200.0 + DRAG_THRESHOLD - 1.0, 22.0);
            assert_eq!(rt.take_titlebar_action(), None, "below drag threshold");
            rt.pointer_move(200.0 + DRAG_THRESHOLD, 22.0);
            assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag), "at drag threshold");
            rt.pointer_up(200.0 + DRAG_THRESHOLD, 22.0);
        }

        // 3. Cross-region pairing: never pairs with DragOnly; pairs with Drag.
        let click = |rt: &mut Runtime<S>, t: f64, x: f32| {
            rt.frame.test_clock_mut().unwrap().seek(t);
            rt.pointer_down(x, 22.0);
            let act = rt.take_titlebar_action();
            rt.pointer_up(x, 22.0);
            act
        };
        let _ = click(&mut rt, 2.0, 159.0);
        assert_ne!(click(&mut rt, 2.1, 161.0), Some(TitlebarAction::DoubleClick), "defer={defer}: DragOnly -> Thresholded");
        assert_ne!(click(&mut rt, 2.2, 159.0), Some(TitlebarAction::DoubleClick), "defer={defer}: Thresholded -> DragOnly");
        let _ = click(&mut rt, 3.0, 239.0);
        assert_eq!(click(&mut rt, 3.1, 241.0), Some(TitlebarAction::DoubleClick), "defer={defer}: Thresholded -> Drag");

        // 4. Interactive child [0..40] and .no_window_drag() [40..80] keep presses.
        assert_eq!(click(&mut rt, 4.0, 20.0), None);
        rt.frame(4.016);
        assert_eq!(rt.state.clicks, 1, "defer={defer}: button inside window_drag_thresholded clicks");
        assert_eq!(click(&mut rt, 4.1, 60.0), None, "defer={defer}: no_window_drag inside window_drag_thresholded");

        // 5. Touch: double-tap zooms, drag past slop drags, long-press opens window menu.
        rt.set_window_menu_trigger(WindowMenuTrigger::OnRelease);
        rt.frame.test_clock_mut().unwrap().seek(5.0);
        rt.touch(1, TouchPhase::Started, 200.0, 22.0, 5.0);
        assert_eq!(rt.take_titlebar_action(), None);
        rt.touch(1, TouchPhase::Ended, 200.0, 22.0, 5.05);
        rt.frame.test_clock_mut().unwrap().seek(5.15);
        rt.touch(2, TouchPhase::Started, 200.0, 22.0, 5.15);
        assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick), "defer={defer}: touch double-tap");
        rt.touch(2, TouchPhase::Ended, 200.0, 22.0, 5.2);

        rt.frame.test_clock_mut().unwrap().seek(6.0);
        rt.touch(3, TouchPhase::Started, 200.0, 22.0, 6.0);
        rt.touch(3, TouchPhase::Moved, 215.0, 22.0, 6.02);
        assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag), "defer={defer}: touch drag past slop");
        rt.touch(3, TouchPhase::Ended, 215.0, 22.0, 6.05);

        rt.frame.test_clock_mut().unwrap().seek(7.0);
        rt.touch(4, TouchPhase::Started, 200.0, 22.0, 7.0);
        rt.frame.test_clock_mut().unwrap().seek(7.55);
        rt.frame(7.55);
        assert_eq!(rt.take_window_menu(), Some(WindowMenu::Pointer), "defer={defer}: touch long-press menu");
        rt.touch(4, TouchPhase::Ended, 200.0, 22.0, 7.6);

        // 6. Secondary click opens window menu on bare area; child on_secondary_press wins.
        for trigger in [WindowMenuTrigger::OnPress, WindowMenuTrigger::OnRelease] {
            rt.set_window_menu_trigger(trigger);
            rt.secondary_down(200.0, 22.0);
            let on_down = rt.take_window_menu();
            rt.secondary_up(200.0, 22.0);
            let on_up = rt.take_window_menu();
            assert_eq!(
                (on_down, on_up),
                match trigger {
                    WindowMenuTrigger::OnPress => (Some(WindowMenu::Pointer), None),
                    WindowMenuTrigger::OnRelease => (None, Some(WindowMenu::Pointer)),
                    WindowMenuTrigger::None => unreachable!(),
                },
                "defer={defer} trigger={trigger:?}: secondary menu on window_drag_thresholded",
            );
            rt.secondary_down(100.0, 22.0);
            assert_eq!(rt.take_window_menu(), None);
            rt.secondary_up(100.0, 22.0);
            assert_eq!(rt.take_window_menu(), None);
        }
        rt.frame(7.7);
        assert_eq!(rt.state.ctx_clicks, 2, "defer={defer}: child on_secondary_press preserved");
    }

    // 7. Windows bare hit-test excludes Thresholded while keeping Drag and DragOnly.
    #[cfg(target_os = "windows")]
    {
        let mut rt = Runtime::new(S::default(), view, (400.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let thresh_i = rt.core().primary_target(200.0, 22.0).unwrap();
        let only_i = rt.core().primary_target(140.0, 22.0).unwrap();
        let normal_i = rt.core().primary_target(320.0, 22.0).unwrap();
        assert!(rt.core().bare_drag_region(thresh_i));
        assert!(!rt.core().win32_bare_drag_region(thresh_i), "Thresholded must stay HTCLIENT");
        assert!(rt.core().win32_bare_drag_region(only_i), "DragOnly stays HTCAPTION");
        assert!(rt.core().win32_bare_drag_region(normal_i), "Drag stays HTCAPTION");
        let hits = rt.core().window_drag_hits();
        assert_eq!(super::drag_hit_at(&hits, 200.0, 22.0), super::DragHitKind::Client);
        assert_eq!(super::drag_hit_at(&hits, 140.0, 22.0), super::DragHitKind::Caption { double_click: false });
        assert_eq!(super::drag_hit_at(&hits, 320.0, 22.0), super::DragHitKind::Caption { double_click: true });

        let mut solo = Runtime::new(
            (),
            |_: &(), _: &mut Cx<()>| el().key("bar").size(400.0, 44.0).window_drag_thresholded(),
            (400.0, 120.0),
            Env::new(true, 1.0),
        );
        solo.frame(0.0);
        assert!(solo.core().window_drag_hits().is_empty(), "thresholded-only tree emits no caption hits");
    }

    // 8. Packing, predicates, round-trip overwrites, and strict El/Node/WindowDrag sizes.
    assert!(el().window_drag().cold.is_empty(), "window_drag must not allocate ElCold");
    assert!(el().no_window_drag().cold.is_empty(), "no_window_drag must not allocate ElCold");
    assert_eq!(el().window_drag_thresholded().window_drag_mode(), WindowDrag::Thresholded);
    assert!(WindowDrag::Thresholded.is_drag() && WindowDrag::Thresholded.allows_double_click());
    assert!(WindowDrag::Drag.is_drag() && WindowDrag::Drag.allows_double_click());
    assert!(WindowDrag::DragOnly.is_drag() && !WindowDrag::DragOnly.allows_double_click());
    assert!(!WindowDrag::NoDrag.is_drag() && !WindowDrag::NoDrag.allows_double_click());
    assert_eq!(el().window_drag_thresholded().window_drag().window_drag_mode(), WindowDrag::Drag);
    assert_eq!(el().window_drag_thresholded().no_window_drag().window_drag_mode(), WindowDrag::NoDrag);
    assert_eq!(el().window_drag_thresholded().window_drag_only().window_drag_mode(), WindowDrag::DragOnly);
    assert_eq!(el().window_drag_only().window_drag_thresholded().window_drag_mode(), WindowDrag::Thresholded);
    assert_eq!(el().window_drag_thresholded().window_resize(ResizeEdge::SouthEast).window_drag_mode(), WindowDrag::Resize(ResizeEdge::SouthEast));
    assert_eq!(el().window_resize(ResizeEdge::North).window_drag_thresholded().window_drag_mode(), WindowDrag::Thresholded);
    assert_eq!(std::mem::size_of::<WindowDrag>(), 1);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
        assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136, "Node must remain strictly 136 bytes");
        assert!(std::mem::size_of::<crate::runtime::types::NodeCold>() <= 160, "NodeCold must remain <= 160 bytes");
    }
}
