use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use rune::{Cx, El, Env, Runtime, SwipeEdge, el, text};

use super::{Drawer, DrawerMap, DrawerPhase, DrawerState, drawer_edge_strip_key, drawer_key, drawer_map};
use crate::{Button, Kit, root};

struct App {
    key: &'static str,
    drawer: DrawerState,
    edge: SwipeEdge,
    pointer_edge_drag: bool,
    reduced: bool,
    clicks: usize,
    opens: usize,
    map: OnceCell<Rc<RefCell<DrawerMap>>>,
}

impl App {
    fn new(key: &'static str, edge: SwipeEdge, pointer_edge_drag: bool) -> Self {
        Self {
            key,
            drawer: DrawerState::new(),
            edge,
            pointer_edge_drag,
            reduced: false,
            clicks: 0,
            opens: 0,
            map: OnceCell::new(),
        }
    }
}

fn view(s: &App, cx: &mut Cx<App>) -> El {
    s.map.get_or_init(drawer_map);
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let drawer = Drawer::new(s.key, &s.drawer)
        .edge(s.edge)
        .width(300.0)
        .edge_width(24.0)
        .pointer_edge_drag(s.pointer_edge_drag)
        .reduced_motion(s.reduced)
        .bind(|s: &mut App| &mut s.drawer)
        .on_open(|s: &mut App| s.opens += 1)
        .child(text("Drawer content"));
    let under_btn = Button::new("Menu")
        .on_press(|s: &mut App| s.clicks += 1)
        .build(&k)
        .key("under-btn")
        .pin(Some(0.0), Some(0.0), None, None)
        .size(80.0, 40.0);
    let open_btn = Button::new("Open")
        .on_press(|s: &mut App| drop(s.drawer.open()))
        .build(&k)
        .key("open-btn")
        .pin(Some(360.0), Some(0.0), None, None)
        .size(80.0, 40.0);
    let shell = el().key("shell").w_full().h_full().child(under_btn).child(open_btn);
    let base = drawer.attach_edge_swipe(shell, cx);
    drawer.build(&k, cx, &mut layer);
    root(base, layer)
}

fn settle(rt: &mut Runtime<App>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

#[test]
fn closed_pointer_edge_drag_passes_clicks_and_claims_inward_drag() {
    let mut rt = Runtime::new(App::new("nav", SwipeEdge::Left, true), view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some(drawer_edge_strip_key("nav").as_str())));
    assert!(!rt.state.drawer.is_visible());

    // Zero-movement click inside the 24 pt edge strip reaches the underlying button.
    rt.pointer_down(10.0, 20.0);
    rt.pointer_up(10.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    assert!(!rt.state.drawer.is_visible());

    // Small jitter within slop still clicks the underlying button.
    rt.pointer_down(10.0, 20.0);
    rt.pointer_move(13.0, 20.0);
    rt.pointer_up(13.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 2);
    assert!(!rt.state.drawer.is_visible());

    // Vertical and outward drags reject instead of opening the drawer.
    rt.pointer_down(10.0, 20.0);
    rt.pointer_move(10.0, 50.0);
    rt.pointer_up(10.0, 50.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.drawer.is_visible());

    // Outward drag rejects instead of opening; releasing at (2, 20) still inside the 80x40 button
    // (which has no drag handler) fires a press, incrementing clicks to 3.
    rt.pointer_down(16.0, 20.0);
    rt.pointer_move(2.0, 20.0);
    rt.pointer_up(2.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.drawer.is_visible());
    assert_eq!(rt.state.clicks, 3);

    // Short inward horizontal drag past slop that still releases INSIDE the 80x40 button cancels
    // the button press (no click) and snaps back closed without opening.
    rt.pointer_down(10.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(30.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.drawer.phase(), DrawerPhase::DraggingOpen { .. }));
    rt.pointer_up(30.0, 20.0);
    settle(&mut rt);
    assert_eq!(rt.state.clicks, 3, "claimed inward drag released inside button must not click");
    assert!(!rt.state.drawer.is_open());

    // Inward horizontal drag past slop claims the gesture, cancels the button press, and opens.
    rt.pointer_down(10.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(160.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 3, "claimed edge drag must cancel underlying button press");
    assert!(matches!(rt.state.drawer.phase(), DrawerPhase::DraggingOpen { .. }));

    rt.pointer_up(160.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drawer.is_open());
    assert_eq!(rt.state.opens, 1);
    assert_eq!(rt.state.clicks, 3);
}

#[test]
fn right_edge_override_on_default_state_animates_from_right_edge() {
    // `DrawerState::new()` defaults to `SwipeEdge::Left`; `.edge(SwipeEdge::Right)` must drive `closed_x = +300`.
    let mut rt = Runtime::new(App::new("right", SwipeEdge::Right, false), view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    let map = rt.state.map.get().expect("drawer map slot").clone();
    assert_eq!(map.borrow().0.get("right").map(|slot| slot.offset.get()), Some([300.0, 0.0]));

    // Trigger programmatic open via click and advance a few frames mid-entrance.
    rt.pointer_down(400.0, 20.0);
    rt.pointer_up(400.0, 20.0);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.drawer.is_open());
    let (mid_rect, _) = rt.presented(&drawer_key("right")).expect("right drawer presented mid-entrance");
    assert!(mid_rect[0] > 500.0, "right-edge drawer must enter from the right of rest x=500, got x={}", mid_rect[0]);

    settle(&mut rt);
    let (rest_rect, _) = rt.presented(&drawer_key("right")).expect("right drawer presented at rest");
    assert!((rest_rect[0] - 500.0).abs() < 1.0, "expected rest x=500, got {}", rest_rect[0]);
}

#[test]
fn interactive_drag_open_does_not_double_apply_entrance_transition() {
    // Left edge: 108 pt inward minus 8 pt slop => dx=100 => offset=-200 (not doubled to -500).
    let mut left_rt = Runtime::new(App::new("nav-l", SwipeEdge::Left, true), view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut left_rt);

    left_rt.pointer_down(10.0, 100.0);
    left_rt.frame(1.0 / 60.0);
    left_rt.pointer_move(118.0, 100.0);
    left_rt.frame(1.0 / 60.0);
    assert!(
        matches!(left_rt.state.drawer.phase(), DrawerPhase::DraggingOpen { drag_dx, .. } if (drag_dx - 100.0).abs() < 1.0)
    );
    let (left_rect, _) = left_rt.presented(&drawer_key("nav-l")).expect("left drawer presented during drag");
    assert!(
        (left_rect[0] - (-200.0)).abs() < 5.0,
        "left drag-open must reflect only live offset -200, got {}",
        left_rect[0]
    );

    // Right edge override on default state: -108 pt minus 8 pt slop => dx=-100 => x=500+200=700 (not 1000).
    let mut right_rt =
        Runtime::new(App::new("nav-r", SwipeEdge::Right, true), view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut right_rt);

    right_rt.pointer_down(790.0, 100.0);
    right_rt.frame(1.0 / 60.0);
    right_rt.pointer_move(682.0, 100.0);
    right_rt.frame(1.0 / 60.0);
    assert!(
        matches!(right_rt.state.drawer.phase(), DrawerPhase::DraggingOpen { drag_dx, .. } if (drag_dx - (-100.0)).abs() < 1.0)
    );
    let (right_rect, _) = right_rt.presented(&drawer_key("nav-r")).expect("right drawer presented during drag");
    assert!(
        (right_rect[0] - 700.0).abs() < 5.0,
        "right drag-open must reflect only live offset +200 (x=700), got {}",
        right_rect[0]
    );
}

#[test]
fn pointer_edge_drag_competes_with_underlying_gesture_arena_child() {
    use rune::{GesturePhase, PanRecognizer, RecognizerOutput, TapRecognizer};

    struct ArenaApp {
        drawer: DrawerState,
        taps: usize,
        v_pans_began: usize,
        v_pans_ended: usize,
        opens: usize,
    }
    fn arena_view(s: &ArenaApp, cx: &mut Cx<ArenaApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let drawer = Drawer::new("arena-nav", &s.drawer)
            .edge(SwipeEdge::Left)
            .width(300.0)
            .edge_width(24.0)
            .pointer_edge_drag(true)
            .bind(|s: &mut ArenaApp| &mut s.drawer)
            .on_open(|s: &mut ArenaApp| s.opens += 1)
            .child(text("Drawer"));
        let child = el().key("arena-child").pin(Some(0.0), Some(0.0), None, None).size(200.0, 200.0).on_gesture_arena(
            |arena| {
                arena.add(TapRecognizer::exclusive());
                arena.add(PanRecognizer::vertical());
            },
            |s: &mut ArenaApp, out, _| match out.output {
                RecognizerOutput::Tap { .. } => s.taps += 1,
                RecognizerOutput::Pan { phase: GesturePhase::Began, .. } => s.v_pans_began += 1,
                RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: false, .. } => {
                    s.v_pans_ended += 1;
                }
                _ => {}
            },
        );
        let shell = el().key("shell").w_full().h_full().child(child);
        let base = drawer.attach_edge_swipe(shell, cx);
        drawer.build(&k, cx, &mut layer);
        root(base, layer)
    }

    let mut rt = Runtime::new(
        ArenaApp { drawer: DrawerState::new(), taps: 0, v_pans_began: 0, v_pans_ended: 0, opens: 0 },
        arena_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // Tap inside the 24 pt edge zone reaches the underlying TapRecognizer.
    rt.pointer_down(10.0, 20.0);
    rt.pointer_up(10.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 1);
    assert!(!rt.state.drawer.is_visible());

    // Vertical drag inside the 24 pt edge zone rejects the edge recognizer and fires child PanRecognizer.
    rt.pointer_down(10.0, 20.0);
    rt.pointer_move(10.0, 60.0);
    rt.pointer_up(10.0, 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.v_pans_began, 1);
    assert_eq!(rt.state.v_pans_ended, 1);
    assert!(!rt.state.drawer.is_visible());

    // Horizontal drag starting outside the 24 pt edge zone rejects immediately and never opens the drawer.
    rt.pointer_down(60.0, 20.0);
    rt.pointer_move(200.0, 20.0);
    rt.pointer_up(200.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.drawer.is_visible());

    // Inward horizontal drag starting inside the 24 pt edge zone cancels underlying recognizers and opens.
    rt.pointer_down(10.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(160.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.drawer.phase(), DrawerPhase::DraggingOpen { .. }));
    rt.pointer_up(160.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drawer.is_open());
    assert_eq!(rt.state.opens, 1);
    assert_eq!(rt.state.taps, 1);
    assert_eq!(rt.state.v_pans_began, 1);
}

#[test]
fn pointer_edge_drag_does_not_promote_sole_pan_child_on_touch_or_out_of_zone() {
    use rune::{GesturePhase, PanRecognizer, RecognizerOutput, TouchPhase};

    struct SingleApp {
        drawer: DrawerState,
        clicks: usize,
        v_pans_began: usize,
        v_pans_ended: usize,
        opens: usize,
    }
    fn single_view(s: &SingleApp, cx: &mut Cx<SingleApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let drawer = Drawer::new("single-nav", &s.drawer)
            .edge(SwipeEdge::Left)
            .width(300.0)
            .edge_width(24.0)
            .pointer_edge_drag(true)
            .reduced_motion(true)
            .bind(|s: &mut SingleApp| &mut s.drawer)
            .on_open(|s: &mut SingleApp| s.opens += 1)
            .child(text("Drawer"));
        let btn = Button::new("Action")
            .on_press(|s: &mut SingleApp| s.clicks += 1)
            .build(&k)
            .key("single-btn")
            .pin(Some(0.0), Some(0.0), None, None)
            .size(100.0, 40.0);
        // Only PanRecognizer::vertical() (no TapRecognizer): if PointerEdgePanRecognizer entered
        // the arena and rejected on Down, try_promote_sole_survivor would immediately promote it
        // and suppress the underlying button click and touch edge gesture.
        let child = el().key("single-pan-child").pin(Some(0.0), Some(0.0), None, None).size(200.0, 200.0).on_gesture_arena(
            |arena| {
                arena.add(PanRecognizer::vertical());
            },
            |s: &mut SingleApp, out, _| match out.output {
                RecognizerOutput::Pan { phase: GesturePhase::Began, .. } => s.v_pans_began += 1,
                RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: false, .. } => {
                    s.v_pans_ended += 1;
                }
                _ => {}
            },
        ).child(btn);
        let shell = el().key("single-shell").w_full().h_full().child(child);
        let base = drawer.attach_edge_swipe(shell, cx);
        drawer.build(&k, cx, &mut layer);
        root(base, layer)
    }

    let mut rt = Runtime::new(
        SingleApp { drawer: DrawerState::new(), clicks: 0, v_pans_began: 0, v_pans_ended: 0, opens: 0 },
        single_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    // (a) Out-of-zone click and in-zone touch tap both reach the button without promoting pan.
    rt.pointer_down(60.0, 20.0);
    rt.pointer_up(60.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    assert_eq!(rt.state.v_pans_began, 0);

    rt.touch(1, TouchPhase::Started, 10.0, 20.0, 0.0);
    rt.touch(1, TouchPhase::Ended, 10.0, 20.0, 0.05);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 2);
    assert_eq!(rt.state.v_pans_began, 0);

    // (b) Out-of-zone vertical pan still fires.
    rt.pointer_down(60.0, 60.0);
    rt.pointer_move(60.0, 120.0);
    rt.pointer_up(60.0, 120.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.v_pans_began, 1);
    assert_eq!(rt.state.v_pans_ended, 1);
    assert_eq!(rt.state.clicks, 2);

    // (c) In-zone inward pointer drag still opens the drawer.
    rt.pointer_down(10.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(160.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.drawer.phase(), DrawerPhase::DraggingOpen { .. }));
    rt.pointer_up(160.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drawer.is_open());
    assert_eq!(rt.state.opens, 1);
    assert_eq!(rt.state.clicks, 2);
    assert_eq!(rt.state.v_pans_began, 1);
}
