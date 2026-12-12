//! Drag outs from an overlay: which presses and releases start one, and its end reaching a
//! hidden overlay.

use super::*;
use super::tests::present;

#[derive(Default)]
struct Drags { starts: u32, ended: Vec<crate::DragOutcome> }

/// A tile that drags out, counting its drag starts and ends, in an overlay taking `input`.
fn drag_overlay(name: &'static str, input: OverlayInput) -> Overlay<Drags> {
    fn view(_: &Drags, _: &mut Cx<Drags>) -> El {
        crate::el().child(crate::el().key("tile").size(100.0, 40.0).hit()
            .drag_out(|_: &Drags| Some(crate::DragItem::new().text("tile")))
            .on_drag_start(|s: &mut Drags, _| s.starts += 1)
            .on_drag_end(|s: &mut Drags, outcome, _| s.ended.push(outcome)))
    }
    let app = AppSpec::new(name, (200.0, 50.0), Drags::default, view);
    let spec = OverlaySpec::new(name, app.size, view).options(OverlayOptions { input, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, Drags::default(), &app);
    overlay.rt.wall_start = None;
    present(&mut overlay, crate::time::now());
    overlay
}

/// A quick flick: no drag event reaches the view before the Up, whose position is past the drag
/// threshold. No drag out starts, through winit's button events or, on macOS, the native monitor.
#[test]
fn a_release_past_the_threshold_does_not_start_a_drag_out() {
    let mut overlay = drag_overlay("flick", OverlayInput::default());
    overlay.rt.pointer_move(10.0, 10.0);
    overlay.left_button(true, None);
    overlay.left_button(false, Some((60.0, 10.0)));
    assert!(overlay.rt.take_drag_out().is_none());
    present(&mut overlay, crate::time::now());
    assert_eq!(overlay.rt.state.starts, 0);

    #[cfg(target_os = "macos")]
    {
        let mut overlay = drag_overlay("native flick", OverlayInput::All);
        let pointer = crate::platform::macos::PointerState::new(OverlayInput::All, crate::input::pointer_observer::FollowMode::None, None);
        pointer.record_click(true, 10.0, 10.0);
        overlay.native_moved(&pointer, 10.0, 10.0);
        overlay.native_left(&pointer, true);
        pointer.record_click(false, 60.0, 10.0);
        overlay.native_moved(&pointer, 60.0, 10.0);
        overlay.native_left(&pointer, false);
        pointer.released();
        overlay.rt.frame(0.0);
        assert_eq!(overlay.rt.state.starts, 0, "the button was up: no OS drag");
        assert!(!overlay.rt.pointer_captured());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn overlay_a_stale_up_ahead_of_an_unmatched_press_leaves_its_drag_out_armed() {
    let mut overlay = drag_overlay("drag out", OverlayInput::All);
    let pointer = crate::platform::macos::PointerState::new(OverlayInput::All, crate::input::pointer_observer::FollowMode::None, None);
    pointer.record_click(true, 10.0, 10.0);
    overlay.native_moved(&pointer, 10.0, 10.0);
    overlay.native_left(&pointer, true);
    // A's Up is seen but winit never delivers it, so it stays queued ahead of B's Down.
    pointer.record_click(false, 12.0, 10.0);
    pointer.record_click(true, 12.0, 10.0);
    overlay.native_moved(&pointer, 12.0, 10.0);
    overlay.native_left(&pointer, true);
    assert!(overlay.rt.pointer_captured(), "B is held, unmatched");
    overlay.native_moved(&pointer, 60.0, 10.0);
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.starts, 1, "A's stale Up says nothing about B's button: B's drag starts, as on dev");
}

#[cfg(target_os = "macos")]
#[test]
fn overlay_a_stale_click_taken_for_the_next_press_leaves_its_drag_out_armed() {
    let mut overlay = drag_overlay("drag out", OverlayInput::All);
    let pointer = crate::platform::macos::PointerState::new(OverlayInput::All, crate::input::pointer_observer::FollowMode::None, None);
    let click = |overlay: &mut Overlay<Drags>, down: bool| {
        pointer.record_click(down, 10.0, 10.0);
        overlay.native_moved(&pointer, 10.0, 10.0);
        overlay.native_left(&pointer, down);
        if !down { pointer.released(); }
    };
    click(&mut overlay, true); // A
    pointer.record_click(false, 10.0, 10.0); // A's Up is swallowed: seen, never delivered
    click(&mut overlay, true); // B, unmatched behind A's Up
    click(&mut overlay, false); // B's Up takes A's queued Up, leaving B's Down and Up queued
    click(&mut overlay, true); // C takes B's stale Down
    assert!(overlay.rt.pointer_captured(), "C is held");
    overlay.native_moved(&pointer, 60.0, 10.0);
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.starts, 1, "B's stale Up says nothing about C's button: C's drag starts, as on dev");
}

#[cfg(target_os = "macos")]
#[test]
fn overlay_drag_past_the_threshold_with_the_button_down_starts_an_os_drag() {
    let mut overlay = drag_overlay("drag out", OverlayInput::All);
    let pointer = crate::platform::macos::PointerState::new(OverlayInput::All, crate::input::pointer_observer::FollowMode::None, None);
    pointer.record_click(true, 10.0, 10.0);
    overlay.native_moved(&pointer, 10.0, 10.0);
    overlay.native_left(&pointer, true);
    overlay.native_moved(&pointer, 60.0, 10.0);
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.starts, 1);
}

#[test]
fn a_hidden_overlay_still_runs_on_drag_end() {
    let mut overlay = drag_overlay("hidden drag end", OverlayInput::default());
    assert!(!overlay.presence.shown());
    overlay.rt.drag_end_sink().borrow_mut().push(("#0/tile".into(), crate::DragOutcome::Copied));
    overlay.drag_ends_due();
    assert_eq!(overlay.rt.state.ended, [crate::DragOutcome::Copied]);
}

#[test]
fn overlay_drag_out_without_live_backing_cancels_once_and_delivers_on_drag_end() {
    let mut overlay = drag_overlay("drag cancel", OverlayInput::All);
    overlay.cursor_moved(10.0, 10.0);
    overlay.left_button(true, None);
    // Moving past DRAG_THRESHOLD triggers begin_drag_out(); with no live native surface,
    // begin_drag_out cancels cleanly so on_drag_start is paired with on_drag_end(Cancelled).
    overlay.cursor_moved(10.0 + crate::drag_out::DRAG_THRESHOLD + 12.0, 10.0);
    overlay.rt.frame(0.0);
    assert_eq!(overlay.rt.state.starts, 1);
    assert_eq!(overlay.rt.state.ended, [crate::DragOutcome::Cancelled]);
}

#[test]
fn overlay_file_drop_steps_deliver_on_drop_hover_and_on_drop_files() {
    use std::path::PathBuf;

    #[derive(Default)]
    struct DropState {
        hovers: Vec<bool>,
        dropped: Vec<Vec<PathBuf>>,
    }

    fn view(_: &DropState, _: &mut Cx<DropState>) -> El {
        crate::el().child(
            crate::el()
                .key("shelf")
                .size(160.0, 60.0)
                .hit()
                .on_drop_hover(|s: &mut DropState, over, _| s.hovers.push(over))
                .on_drop_files(|s: &mut DropState, files, _| s.dropped.push(files.to_vec())),
        )
    }

    let app = AppSpec::new("drop-overlay", (200.0, 80.0), DropState::default, view);
    let spec = OverlaySpec::new("drop-overlay", app.size, view)
        .options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, DropState::default(), &app);
    overlay.rt.wall_start = None;
    present(&mut overlay, crate::time::now());

    let path = PathBuf::from("/tmp/sample.png");
    let queued = overlay.core.files.dispatch_steps(
        overlay.rt.core_mut(),
        vec![
            crate::window::FileStep::Enter(vec![path.clone()], Some((20.0, 20.0))),
            crate::window::FileStep::Move((40.0, 25.0)),
        ],
        |_| None,
        |_| None,
    );
    assert!(queued);
    overlay.rt.frame(1.0 / 60.0);
    assert_eq!(overlay.rt.state.hovers, [true]);

    let queued = overlay.core.files.dispatch_steps(
        overlay.rt.core_mut(),
        vec![crate::window::FileStep::Drop(vec![path.clone()], Some((40.0, 25.0)))],
        |_| None,
        |_| None,
    );
    assert!(queued);
    overlay.rt.frame(1.0 / 60.0);
    assert_eq!(overlay.rt.state.dropped, vec![vec![path]]);
    assert_eq!(overlay.rt.state.hovers, [true, false]);
}
