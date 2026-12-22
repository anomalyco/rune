//! `Tx::live_only` on the physical key path native windows use, and debug builds' check that
//! a live-only handler didn't change what the view reads.
use super::*;
use crate::{Cx, El, Env, Key, Live, Mods, PhysicalInput, PhysicalKeyCode, el, text};

struct S {
    /// Read by the view.
    count: u32,
    /// Handlers bump `count` (what the view reads) as well as `pan`.
    misuse: bool,
    pan: Live<[f32; 2]>,
    physical: usize,
}

impl S {
    fn nudge(&mut self, tx: &mut Tx) {
        let [x, y] = self.pan.get();
        self.pan.set([x + 10.0, y]);
        if self.misuse { self.count += 1; }
        tx.live_only();
    }
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    el().size(200.0, 200.0)
        .child(el().key("camera").size(50.0, 50.0).live_offset(&s.pan).on_press(|s: &mut S| s.count += 1))
        .child(text(format!("{}", s.count)).key("count"))
        .child(el().key("recorder").size(40.0, 40.0).focusable(true)
            .on_physical_input(|s: &mut S, e, tx| {
                if !matches!(e, PhysicalInput::Key { pressed: false, .. }) { return false; }
                s.physical += 1;
                s.nudge(tx);
                true
            }))
        .on_key_up(|s: &mut S, _, tx| { s.nudge(tx); true })
}

fn app(misuse: bool) -> Runtime<S> {
    let state = S { count: 0, misuse, pan: Live::new([0.0, 0.0]), physical: 0 };
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, e, tx| { if e.key != Key::Right { return false; } s.nudge(tx); true });
    rt.frame(0.0);
    rt
}

fn key(code: PhysicalKeyCode, key: Key, pressed: bool) -> (PhysicalInput, Option<KeyEvent>) {
    (PhysicalInput::Key { key: code, mods: Mods::default(), pressed, repeat: false, text: None, consumed_mods: Default::default() }, Some(KeyEvent { key, mods: Mods::default() }))
}

fn camera_x(rt: &Runtime<S>) -> f32 {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some("camera")).unwrap().rect[0]
}

#[test]
fn physical_keys_and_their_releases_can_be_live_only() {
    let mut rt = app(false);
    rt.check_live_only(false);
    let before = rt.stats.commits;
    let (ev, fallback) = key(PhysicalKeyCode::ArrowRight, Key::Right, true);
    rt.physical_with_fallback(ev, fallback);
    rt.frame(1.0 / 120.0);
    let (ev, fallback) = key(PhysicalKeyCode::ArrowRight, Key::Right, false);
    rt.physical_with_fallback(ev, fallback);
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert_eq!((rt.stats.commits - before, rt.frame.live_only_skips), (0, 2), "on_key, then on_key_up");
    assert_eq!(camera_x(&rt), 20.0, "the frames drew both");

    // A key the app declines goes on to Rune's own handling; Tab onto a non-input control
    // moves focus locally via KeyOutcome::Local without running a view commit.
    let (ev, fallback) = key(PhysicalKeyCode::Tab, Key::Tab, true);
    rt.physical_with_fallback(ev, fallback);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.commits - before, 0);
    assert!(
        rt.elements().into_iter().any(|e| e.key.as_deref() == Some("recorder") && e.focused),
        "declined Tab must still move focus to recorder"
    );
}

#[test]
fn a_physical_release_heard_at_rest_can_be_live_only() {
    let mut rt = app(false);
    rt.check_live_only(false);
    let (x, y) = rt.find("recorder").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    for _ in 0..60 { rt.frame(1.0 / 120.0); }
    let before = rt.stats.commits;
    // No logical key: the focused handler hears it at once, outside a frame.
    let event = PhysicalInput::Key { key: PhysicalKeyCode::ShiftLeft, mods: Mods::default(), pressed: false, repeat: false, text: None, consumed_mods: Default::default() };
    assert!(rt.physical_with_fallback(event, None), "it still asks for a frame to draw");
    assert!(!rt.commit.dirty);
    rt.frame(1.0 / 120.0);
    assert_eq!((rt.state.physical, rt.stats.commits - before), (1, 0));
    assert_eq!(camera_x(&rt), 10.0);
}

#[test]
fn debug_builds_warn_when_a_live_only_handler_changed_what_the_view_reads() {
    let mut rt = app(true);
    // A quarter second after the last commit, a live-only event is checked: it commits, and
    // the view built a different count.
    rt.frame(0.5);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.frame.live_only_warnings().len(), 1, "{:?}", rt.frame.live_only_warnings());
    assert!(rt.frame.live_only_warnings()[0].contains("on_key"), "{}", rt.frame.live_only_warnings()[0]);

    // Used as meant, the check commits and stays quiet; events between checks skip the view.
    let mut rt = app(false);
    rt.frame(0.5);
    let before = rt.stats.commits;
    for _ in 0..10 {
        rt.key_up(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(1.0 / 120.0);
    }
    assert!(rt.frame.live_only_warnings().is_empty(), "{:?}", rt.frame.live_only_warnings());
    assert_eq!((rt.stats.commits - before, rt.frame.live_checks(), rt.frame.live_only_skips), (1, 1, 9));
}

#[test]
fn the_check_ignores_a_change_another_event_made_in_the_same_frame() {
    let mut rt = app(false);
    rt.frame(0.5);
    // The release is checked, and then a press in the same frame changes the count.
    rt.key_up(KeyEvent { key: Key::Right, mods: Mods::default() });
    let (x, y) = rt.find("camera").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 120.0);
    assert_eq!((rt.state.count, rt.frame.live_checks()), (1, 1));
    assert!(rt.frame.live_only_warnings().is_empty(), "{:?}", rt.frame.live_only_warnings());
}

#[test]
fn declined_element_key_does_not_hide_an_ancestor_change() {
    fn view(s: &u32, _: &mut Cx<u32>) -> El {
        el().on_key(|s: &mut u32, _, _| { *s += 1; true })
            .child(el().key("field").size(40.0, 40.0).focusable(true)
                .on_key(|_: &mut u32, _, tx| { tx.live_only(); false }))
            .child(text(s.to_string()).key("count"))
    }
    let mut rt = Runtime::new(0, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    let (x, y) = rt.find("field").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    let before = rt.stats.commits;
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state, 1);
    assert_eq!(rt.stats.commits, before + 1);
}

#[test]
fn live_only_does_not_cancel_poll_update_or_later_event_commits() {
    for source in 0..3 {
        let mut rt = app(false);
        rt.check_live_only(false);
        if source == 0 { rt.poll = Some(|s, _, _| { s.count += 1; true }); }
        if source == 1 { rt.update(|s, _| s.count += 1); }
        rt.key_up(KeyEvent { key: Key::Right, mods: Mods::default() });
        if source == 2 {
            let (x, y) = rt.find("camera").unwrap();
            rt.pointer_down(x, y); rt.pointer_up(x, y);
        }
        let before = rt.stats.commits;
        rt.frame(0.0);
        assert_eq!(rt.state.count, 1);
        assert!(rt.stats.commits > before);
        assert_eq!(rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("count")).unwrap().text().unwrap().content, "1");
    }
}

#[test]
fn live_values_published_by_poll_draw_in_that_frame_after_a_scroll_callback() {
    fn view(pan: &Live<[f32; 2]>, _: &mut Cx<Live<[f32; 2]>>) -> El {
        let follow = pan.clone();
        el().size(200.0, 200.0)
            .child(el().key("scroll").size(100.0, 100.0)
                .scroll(crate::ScrollSpec { stick_bottom: false })
                .on_scroll_offset(move |at| { follow.set([at.offset[1], 0.0]); })
                .child(el().size(100.0, 1000.0)))
            .child(el().key("marker").absolute(0.0, 0.0).size(10.0, 10.0).live_offset(pan))
    }
    let mut rt = Runtime::new(Live::new([0.0, 0.0]), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.wheel(50.0, 50.0, -20.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.get(), [20.0, 0.0]);
    assert!(!rt.live_pending(), "the scroll callback's publication was already drawn");
    let commits = rt.stats.commits;
    // A scroll-triggered animation continues through Live values, without rebuilding its view.
    rt.poll = Some(|pan, _, _| { pan.set([pan.get()[0] + 5.0, 0.0]); false });
    for frame in 1..=4 {
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.get()[0], 20.0 + frame as f32 * 5.0);
        let marker = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("marker")).unwrap();
        assert_eq!(marker.rect[0], 20.0 + frame as f32 * 5.0, "poll's position in frame {frame}");
        assert_eq!(rt.stats.commits, commits, "live animation does not rebuild the view");
    }
}

#[test]
fn debug_check_does_not_blame_live_only_for_layout_feedback_before_a_key() {
    let mut rt = app(false);
    rt.frame(0.5);
    // A layout callback changed view state, then a checked event, then another key
    // forces the queue's mid-frame commit rather than the final commit.
    rt.tree.node_mut(0).handlers.on_layout = Some(Rc::new(|s, _, _| s.cast::<S>().unwrap().count += 1));
    rt.core_mut().nodes_replaced();
    rt.frame.queue.push(Action::Layout(rt.tree.node(0).path.clone(), [0.0; 4]));
    rt.key_up(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Left, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.frame.live_only_warnings().is_empty(), "{:?}", rt.frame.live_only_warnings());
}

#[test]
fn retained_exit_pruning_does_not_change_the_view_print() {
    let mut rt = app(false);
    let before = rt.view_print();
    let id = rt.tree.iter_nodes().last().unwrap().id;
    rt.core_mut().scene_remove(id);
    let exiting = rt.view_print();
    assert!(before.first_difference(&exiting).is_some());
    rt.scene.set_time(10.0); rt.scene.frame(); rt.prune_exited();
    assert_eq!(exiting.first_difference(&rt.view_print()), None);
}

#[test]
fn live_only_keeps_clipboard_scroll_and_wake_requests() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().child(el().key("scroll").size(100.0, 100.0).scroll(crate::ScrollSpec { stick_bottom: false })
            .child(el().size(100.0, 1000.0)))
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.on_key = Some(|_, _, tx| {
        tx.live_only(); tx.copy("copied"); tx.scroll_to_y("scroll", 300.0);
        tx.wake_after(std::time::Duration::from_secs(1)); true
    });
    rt.frame(0.0);
    let before = rt.stats.commits;
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() }); rt.frame(0.0);
    assert_eq!(rt.stats.commits, before);
    assert_eq!(rt.copy_request.as_ref().unwrap().content().text(), "copied");
    let id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("scroll")).unwrap().id;
    assert_eq!(rt.scroll.scrolls[&id].offset, 300.0);
    // The scroll armed a 33 ms hover hold whose wake comes first; the 1 s request stands after it.
    rt.frame(1.0 / 20.0);
    assert_eq!(rt.wake_deadline(), Some(1.0));
}

#[test]
fn local_points_follow_scroll_offsets_in_windows_and_overlays() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().child(el().key("scroll").size(200.0, 200.0).scale(1.5).scroll(crate::ScrollSpec { stick_bottom: false })
            .child(el().size(200.0, 1000.0).child(el().key("target").size(50.0, 50.0))))
    }
    for overlay in [false, true] {
        let mut rt = Runtime::new((), view, (400.0, 400.0), Env::new(true, 2.0));
        rt.host.native_overlay = overlay;
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_y("scroll", 100.0)); rt.frame(0.0);
        let i = rt.tree.find_slot(|n| n.key.as_deref() == Some("target")).unwrap();
        let r = rt.paint.drawn[i];
        let p = rt.pointer_event(i, r[0] + 15.0, r[1] + 30.0);
        assert_eq!((p.x, p.y), (10.0, 20.0));
        assert_eq!((p.window_x, p.window_y), (r[0] + 15.0, r[1] + 30.0));
    }
}

#[test]
fn live_transform_refreshes_hover_paint_without_a_handler() {
    fn view(s: &Live<[f32; 2]>, _: &mut Cx<Live<[f32; 2]>>) -> El {
        el().child(el().key("moving").size(40.0, 40.0).live_offset(s).hover(Color::WHITE))
    }
    let mut rt = Runtime::new(Live::new([100.0, 0.0]), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0); rt.pointer_move(20.0, 20.0); rt.frame(0.0);
    rt.state.set([0.0, 0.0]);
    assert!(rt.frame(0.0), "changed hover paint must schedule its sample frame");
    let id = rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some("moving")).unwrap().id;
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.scene.get(id, P_HOVER), Some(1.0));
}

#[test]
fn a_commit_records_why_for_the_frame_log() {
    for (source, want) in [(0, CommitWhy::POLL), (1, CommitWhy::INPUT)] {
        let mut rt = app(false);
        rt.check_live_only(false);
        rt.frame(0.0);
        rt.commit.clear_commit_why();
        rt.key_up(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(0.0);
        assert_eq!(rt.commit.commit_why(), 0, "a live-only key commits nothing");
        if source == 0 { rt.poll = Some(|s, _, _| { s.count += 1; true }); }
        if source == 1 {
            let (x, y) = rt.find("camera").unwrap();
            rt.pointer_down(x, y); rt.pointer_up(x, y);
        }
        rt.frame(0.0);
        assert_eq!(rt.commit.commit_why() & want, want, "source {source}: {:?}", CommitWhy::names(rt.commit.commit_why()));
    }
}

#[test]
fn live_only_without_live_subscriptions_rests_after_one_frame() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(200.0, 200.0)
            .child(el().key("target").size(100.0, 100.0).focusable(true)
                .on_physical_input(|_: &mut (), e, tx| {
                    if !matches!(e, PhysicalInput::Key { pressed: false, .. }) { return false; }
                    tx.live_only();
                    true
                })
                .on_wheel(|_: &mut (), _, tx| { tx.live_only(); true }))
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.on_key = Some(|_, _, tx| { tx.live_only(); true });
    rt.frame(0.0);
    let (x, y) = rt.find("target").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    for _ in 0..60 { rt.frame(1.0 / 120.0); }
    assert!(!rt.live_pending());
    assert_eq!(rt.core().waiting_work(), None);
    let before = rt.stats.commits;

    // 1. Key handler via physical_with_fallback (native path).
    let (ev, fallback) = key(PhysicalKeyCode::KeyJ, Key::Text("j".into()), true);
    rt.physical_with_fallback(ev, fallback);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.commits, before);
    assert!(!rt.live_pending(), "key live_only must not stick live_pending without subscriptions");
    assert_eq!(rt.core().waiting_work(), None);

    // 2. Physical release observation at rest (outside frame_step).
    let release = PhysicalInput::Key { key: PhysicalKeyCode::ShiftLeft, mods: Mods::default(), pressed: false, repeat: false, text: None, consumed_mods: Default::default() };
    assert!(rt.physical_with_fallback(release, None));
    assert!(!rt.live_pending(), "physical observation must not mark live_pending without subscriptions");
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.commits, before);
    assert!(!rt.live_pending());
    assert_eq!(rt.core().waiting_work(), None);

    // 3. Wheel handler calling live_only.
    rt.wheel(x, y, -20.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.commits, before);
    assert!(!rt.live_pending(), "wheel live_only must not stick live_pending without subscriptions");
    assert_eq!(rt.core().waiting_work(), None);
}

#[test]
fn live_value_published_in_poll_draws_one_frame_without_extra_live_wake() {
    struct SpriteState {
        offset: Live<[f32; 2]>,
        pixels: crate::Pixels,
        step_live: bool,
        step_pixels: bool,
        tick: u32,
    }
    fn view(s: &SpriteState, _: &mut Cx<SpriteState>) -> El {
        el().size(200.0, 200.0)
            .child(el().key("sprite").absolute(0.0, 0.0).size(16.0, 16.0).live_offset(&s.offset).pixels(&s.pixels))
    }
    let state = SpriteState {
        offset: Live::new([0.0, 0.0]),
        pixels: crate::Pixels::new(),
        step_live: false,
        step_pixels: false,
        tick: 0,
    };
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.poll = Some(|s, _, tx| {
        if s.step_live {
            s.step_live = false;
            s.tick += 1;
            s.offset.set([s.tick as f32 * 4.0, 0.0]);
            tx.wake_after(std::time::Duration::from_millis(40));
        }
        if s.step_pixels {
            s.step_pixels = false;
            s.tick += 1;
            let v = (s.tick % 255) as u8;
            s.pixels.set(2, 2, vec![v; 2 * 2 * 4]);
        }
        false
    });
    rt.frame(0.0);
    let commits = rt.stats.commits;
    assert!(!rt.live_pending());

    // Simulate a host loop that draws one frame on each timer tick and keeps drawing
    // while animating or live_pending. Each Live publication in poll must draw once.
    let mut frames_drawn = 0u32;
    for step in 1..=5u32 {
        rt.state.step_live = true;
        loop {
            let animating = rt.frame(0.04);
            frames_drawn += 1;
            if !(animating || rt.live_pending()) { break; }
            assert!(frames_drawn <= 20, "live_pending looped without settling");
        }
        let sprite = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sprite")).unwrap();
        assert_eq!(sprite.rect[0], step as f32 * 4.0, "step {step} drawn on its own frame");
        assert!(!rt.live_pending(), "step {step} must not leave live_pending set after drawing");
    }
    assert_eq!(frames_drawn, 5, "five poll live updates must draw 5 frames, not 10");
    assert_eq!(rt.stats.commits, commits, "poll live updates must not rebuild the view");

    // Fixed-size Pixels (no has_pixel_aspect) published in poll also draws once.
    let mut pixel_frames = 0u32;
    for _ in 0..3 {
        rt.state.step_pixels = true;
        loop {
            let animating = rt.frame(0.04);
            pixel_frames += 1;
            if !(animating || rt.live_pending()) { break; }
            assert!(pixel_frames <= 20, "pixel live_pending looped without settling");
        }
        assert!(!rt.live_pending());
    }
    assert_eq!(pixel_frames, 3, "three fixed-size pixel updates must draw 3 frames");

    // A hidden runtime still retains a publication for when it shows again.
    rt.set_live_visible(false);
    rt.state.offset.set([99.0, 0.0]);
    rt.frame(0.04);
    assert!(!rt.live_pending(), "hidden runtime reports not live_pending while hidden");
    rt.set_live_visible(true);
    assert!(rt.live_pending(), "retained wake resurfaces on show");
}

fn taint_live_only_motion(tx: &mut Tx, instant: bool) {
    tx.live_only();
    tx.animated();
    if instant {
        tx.instant();
    }
    tx.motion(crate::Spring::new(0.9, 0.0));
    tx.color_motion(crate::Spring::new(0.8, 0.0));
    tx.follow_edge();
}

fn assert_tx_motion_clean(tx: &Tx, site: &str) {
    assert_eq!(tx.commit, Commit::Animate, "{site}: live_only leaked commit mode");
    assert!(!tx.asked_motion, "{site}: live_only leaked asked_motion");
    assert!(tx.motion.is_none(), "{site}: live_only leaked motion");
    assert!(!tx.follow_edge, "{site}: live_only leaked follow_edge");
    assert!(tx.color_motion.is_none(), "{site}: live_only leaked color_motion");
}

#[test]
fn live_only_strips_all_five_motion_fields_across_all_nine_runtime_sites() {
    use crate::{
        App, AppSpec, Color, FocusExit, Link, LinkFocusHandler, ScrollSpec, Spring, TextHighlight,
        TextStyle, col,
    };

    // 0. Direct unit check on Tx::strip_live_only_motion.
    let mut tx = Tx::default();
    taint_live_only_motion(&mut tx, true);
    assert_eq!(tx.commit, Commit::Instant);
    assert!(tx.asked_motion && tx.motion.is_some() && tx.follow_edge && tx.color_motion.is_some());
    tx.strip_live_only_motion();
    assert_tx_motion_clean(&tx, "strip_live_only_motion");

    // 1. input/focus/set.rs (on_focus_change) & 2. input/focus/link_focus.rs (on_link_focus)
    // 3. input/pointer/press.rs (finish_pressing_for_stage)
    // 5. selection/highlight_reads.rs (read_highlights_after_layout)
    // 6. input/action.rs (is_physical) & 7. input/action.rs (live_label.is_some())
    // 8. input/physical.rs (physical_with_fallback at rest)
    // 10. frame/latch.rs (finish_update)
    #[derive(Default)]
    struct Matrix {
        focus_cb: usize,
        link_cb: usize,
        press_end_cb: usize,
        hl_cb: usize,
        phys_cb: usize,
        key_up_cb: usize,
        shifted: bool,
    }

    fn matrix_view(s: &Matrix, _: &mut Cx<Matrix>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(240.0, 220.0)
            .child(
                el().key("btn")
                    .size(80.0, 30.0)
                    .focusable(true)
                    .on_press(|_: &mut Matrix, tx: &mut Tx| tx.live_only())
                    .on_focus_change(|s: &mut Matrix, focused, tx| {
                        tx.live_only();
                        if focused {
                            s.focus_cb += 1;
                            taint_live_only_motion(tx, true);
                        }
                    })
                    .on_pressing_change(|s: &mut Matrix, pressing, tx| {
                        if !pressing {
                            s.press_end_cb += 1;
                            taint_live_only_motion(tx, true);
                        } else {
                            tx.live_only();
                        }
                    })
                    .on_physical_input(|s: &mut Matrix, e, tx| {
                        if !matches!(e, PhysicalInput::Key { pressed: false, .. }) {
                            return false;
                        }
                        s.phys_cb += 1;
                        taint_live_only_motion(tx, true);
                        true
                    })
                    .on_key_up(|s: &mut Matrix, _, tx| {
                        s.key_up_cb += 1;
                        taint_live_only_motion(tx, true);
                        true
                    }),
            )
            .child(
                text("Open docs now")
                    .key("links")
                    .selectable(true)
                    .font(style)
                    .w(180.0)
                    .link(Link::new(5..9, "docs"))
                    .on_link_focus_handler(LinkFocusHandler::new(|s: &mut Matrix, id, _, tx| {
                        tx.live_only();
                        if id == Some("docs") {
                            s.link_cb += 1;
                            taint_live_only_motion(tx, true);
                        }
                    })),
            )
            .child(
                col().key("scroll")
                    .size(200.0, 40.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        text("match needle here")
                            .key("row")
                            .font(style)
                            .w_full()
                            .h(20.0)
                            .text_highlight(TextHighlight::new(6..12, Color::WHITE).key("hl")),
                    ),
            )
            .child(
                el().key("spring_box")
                    .mt(if s.shifted { 60.0 } else { 0.0 })
                    .size(40.0, 20.0)
                    .motion(Spring::new(0.4, 0.0)),
            )
    }

    let mut rt = Runtime::new(Matrix::default(), matrix_view, (240.0, 220.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);

    // Site 1: input/focus/set.rs (on_focus_change live_only motion strip).
    rt.update(|_, tx| tx.focus("btn", true));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.focus_cb, 1);
    assert_tx_motion_clean(&rt.frame.pending, "input/focus/set.rs");

    // Site 2: input/focus/link_focus.rs (on_link_focus live_only motion strip).
    rt.update(|_, tx| tx.focus("docs", true));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.link_cb, 1);
    assert_tx_motion_clean(&rt.frame.pending, "input/focus/link_focus.rs");

    // Site 3: input/pointer/press.rs (finish_pressing_for_stage live_only motion strip).
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    rt.frame(1.0 / 60.0);
    {
        let (core, mut app) = rt.split_mut();
        core.finish_pressing_for_stage(&mut app);
    }
    assert_eq!(rt.state.press_end_cb, 1);
    assert_tx_motion_clean(&rt.frame.pending, "input/pointer/press.rs");
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);

    // Site 4: selection/highlight_reads.rs (read_highlights_after_layout live_only motion strip).
    rt.update(|_, tx| {
        tx.read_highlights_after_layout("scroll", ["hl"], |s: &mut Matrix, batch, tx| {
            assert!(batch.highlights[0].is_some());
            s.hl_cb += 1;
            taint_live_only_motion(tx, true);
        });
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hl_cb, 1);
    assert_tx_motion_clean(&rt.frame.pending, "selection/highlight_reads.rs");

    // Focus "btn" cleanly for physical / key_up action sites.
    rt.update(|_, tx| tx.focus("btn", true));
    rt.frame(1.0 / 60.0);
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }

    // Site 5: input/action.rs (is_physical live_only motion strip).
    let release = PhysicalInput::Key {
        key: PhysicalKeyCode::ShiftLeft,
        mods: Mods::default(),
        pressed: false,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    };
    let mut action_tx = Tx::default();
    let phys_res = {
        let (core, mut app) = rt.split_mut();
        core.run_action(&mut app, Action::Physical(release.clone(), None, None), None, None, &mut action_tx)
    };
    assert!(!phys_res.ran, "live_only Action::Physical skips view commit");
    assert_eq!(rt.state.phys_cb, 1);
    assert_tx_motion_clean(&action_tx, "input/action.rs (is_physical)");

    // Site 6: input/action.rs (live_label.is_some() live_only motion strip).
    let mut key_up_tx = Tx::default();
    let ku_res = {
        let (core, mut app) = rt.split_mut();
        core.run_action(
            &mut app,
            Action::KeyUp(KeyEvent { key: Key::Right, mods: Mods::default() }),
            None,
            None,
            &mut key_up_tx,
        )
    };
    assert!(!ku_res.ran, "live_only Action::KeyUp skips view commit");
    assert_eq!(rt.state.key_up_cb, 1);
    assert_tx_motion_clean(&key_up_tx, "input/action.rs (live_label)");

    // Site 7: input/physical.rs (physical_with_fallback at rest live_only motion strip).
    assert!(rt.physical_with_fallback(release, None));
    assert_eq!(rt.state.phys_cb, 2);
    assert!(!rt.commit.dirty);
    assert_tx_motion_clean(&rt.frame.pending, "input/physical.rs");
    rt.frame(1.0 / 60.0);

    // Site 8: frame/latch.rs (finish_update live_only motion strip + no snap of sibling animated commit).
    let y0 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap().rect[1];
    rt.update(|_, tx| taint_live_only_motion(tx, true));
    assert!(!rt.commit.dirty);
    assert_tx_motion_clean(&rt.frame.pending, "frame/latch.rs");
    rt.update(|s, tx| {
        s.shifted = true;
        tx.animated();
    });
    rt.frame(1.0 / 60.0);
    let y1 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap().rect[1];
    assert!(
        y1 < y0 + 59.0,
        "live_only update tx.instant() must not snap sibling animated commit (y0={y0}, y1={y1})"
    );

    // Site 9: frame/mount.rs (on_mount live_only must not leak asked_motion into sibling mount commit).
    #[derive(Default)]
    struct MountMatrix {
        show: bool,
        shifted: bool,
        live_mounts: usize,
        mut_mounts: usize,
    }
    fn mount_view(s: &MountMatrix, _: &mut Cx<MountMatrix>) -> El {
        col().size(200.0, 200.0)
            .child(
                el().key("spring_box")
                    .mt(if s.shifted { 60.0 } else { 0.0 })
                    .size(40.0, 20.0)
                    .motion(Spring::new(0.4, 0.0)),
            )
            .children(s.show.then(|| {
                el().key("live_mounter").size(20.0, 20.0).on_mount(|s: &mut MountMatrix, tx| {
                    s.live_mounts += 1;
                    taint_live_only_motion(tx, false);
                })
            }))
            .children(s.show.then(|| {
                el().key("mut_mounter").size(20.0, 20.0).on_mount(|s: &mut MountMatrix, _| {
                    s.mut_mounts += 1;
                    s.shifted = true;
                })
            }))
    }
    let mut mrt = Runtime::new(MountMatrix::default(), mount_view, (200.0, 200.0), Env::new(true, 1.0));
    mrt.check_live_only(false);
    mrt.on_key = Some(|s, _, _| {
        s.show = true;
        true
    });
    mrt.frame(0.0);
    let my0 = mrt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap().rect[1];
    mrt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    mrt.frame(1.0 / 60.0);
    assert_eq!((mrt.state.live_mounts, mrt.state.mut_mounts), (1, 1));
    let my1 = mrt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap().rect[1];
    assert!(
        (my1 - (my0 + 60.0)).abs() < 1e-3,
        "live_only on_mount tx.animated() must not leak asked_motion into sibling mount commit (my0={my0}, my1={my1})"
    );

    // Site 10: input/focus/keys/tab.rs (on_focus_exit live_only motion strip).
    #[derive(Default)]
    struct ExitState {
        exits: usize,
    }
    fn exit_view(_: &ExitState, _: &mut Cx<ExitState>) -> El {
        col().size(200.0, 100.0)
            .child(el().key("only").role("button").label("only").size(80.0, 28.0).focusable(true))
    }
    let spec = AppSpec::new("exit-live-only", (200.0, 100.0), ExitState::default, exit_view);
    let mut ert = App::new(spec)
        .on_focus_exit(|s: &mut ExitState, _, tx: &mut Tx| {
            s.exits += 1;
            taint_live_only_motion(tx, true);
        })
        .headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    ert.core_mut().set_preserve_host_focus(true);
    ert.frame(0.0);
    ert.update(|_, tx| tx.focus("only", true));
    ert.frame(0.0);
    let mut exit_tx = Tx::default();
    {
        let (core, mut app) = ert.split_mut();
        let redirected = core.exit_host_focus(&mut app, FocusExit::Forward, &mut exit_tx);
        assert!(!redirected);
    }
    assert_eq!(ert.state.exits, 1);
    assert_tx_motion_clean(&exit_tx, "input/focus/keys/tab.rs");
}
#[test]
fn live_only_physical_subtransactions_do_not_snap_sibling_modifiers_or_focus_lost_commits() {
    use crate::{Spring, col};

    // 1. A `live_only` `on_physical_input` calling `tx.instant()` alongside a committing
    //    `App::on_modifiers` calling `tx.animated()` must NOT snap the animated commit.
    #[derive(Default)]
    struct ModMix {
        phys_calls: usize,
        mod_calls: usize,
        shifted: bool,
    }
    fn mod_view(s: &ModMix, _: &mut Cx<ModMix>) -> El {
        col().size(200.0, 200.0)
            .child(
                el().key("target")
                    .size(60.0, 30.0)
                    .focusable(true)
                    .on_physical_input(|s: &mut ModMix, e, tx| {
                        if !matches!(e, PhysicalInput::Modifiers(_)) {
                            return false;
                        }
                        s.phys_calls += 1;
                        taint_live_only_motion(tx, true);
                        true
                    }),
            )
            .child(
                el().key("spring_box")
                    .mt(if s.shifted { 60.0 } else { 0.0 })
                    .size(40.0, 20.0)
                    .motion(Spring::new(0.4, 0.0)),
            )
    }
    let mut rt = Runtime::new(ModMix::default(), mod_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.hooks.on_mods = Some(|s, mods, tx| {
        s.mod_calls += 1;
        if mods.shift {
            s.shifted = true;
            tx.animated();
        }
    });
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("target", true));
    rt.frame(1.0 / 60.0);

    let y0 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap().rect[1];
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    let animating = rt.frame(1.0 / 60.0);
    let y1 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap().rect[1];
    assert_eq!((rt.state.phys_calls, rt.state.mod_calls), (1, 1));
    assert!(
        animating && y1 < y0 + 59.0,
        "live_only on_physical_input tx.instant() must not snap sibling on_modifiers animated commit (y0={y0}, y1={y1})"
    );

    // 2. Focus-loss physical handler path (`physical_focus_lost_shared`):
    //    (a) pure live_only `on_physical_input(FocusLost)` + `on_focus_lost` strips all motion;
    //    (b) live_only `on_physical_input(FocusLost)` calling `tx.instant()` alongside a
    //        committing `on_focus_lost` calling `tx.animated()` does NOT snap the commit.
    #[derive(Default)]
    struct LossMix {
        phys_lost: usize,
        obs_lost: usize,
        obs_commit: bool,
        shifted: bool,
    }
    fn loss_view(s: &LossMix, _: &mut Cx<LossMix>) -> El {
        col().size(200.0, 200.0)
            .child(
                el().key("target")
                    .size(60.0, 30.0)
                    .focusable(true)
                    .on_physical_input(|s: &mut LossMix, e, tx| {
                        if !matches!(e, PhysicalInput::FocusLost) {
                            return false;
                        }
                        s.phys_lost += 1;
                        taint_live_only_motion(tx, true);
                        true
                    })
                    .on_focus_lost(|s: &mut LossMix, tx| {
                        s.obs_lost += 1;
                        if s.obs_commit {
                            s.shifted = true;
                            tx.animated();
                        } else {
                            taint_live_only_motion(tx, true);
                        }
                    }),
            )
            .child(
                el().key("spring_box")
                    .mt(if s.shifted { 60.0 } else { 0.0 })
                    .size(40.0, 20.0)
                    .motion(Spring::new(0.4, 0.0)),
            )
    }

    // (a) Pure live_only focus-loss handlers leave `frame.pending` motion-clean.
    let mut lrt = Runtime::new(LossMix::default(), loss_view, (200.0, 200.0), Env::new(true, 1.0));
    lrt.check_live_only(false);
    lrt.frame(0.0);
    lrt.update(|_, tx| tx.focus("target", true));
    lrt.frame(1.0 / 60.0);
    {
        let (core, mut app) = lrt.split_mut();
        let (changed, _) = core.physical_focus_lost_shared(&mut app);
        assert!(changed);
    }
    assert_eq!((lrt.state.phys_lost, lrt.state.obs_lost), (1, 1));
    assert_tx_motion_clean(&lrt.frame.pending, "physical_focus_lost_shared (pure live_only)");

    // (b) Mixed live_only `on_physical_input(FocusLost)` tx.instant() + committing `on_focus_lost` tx.animated().
    let mut mrt = Runtime::new(
        LossMix { obs_commit: true, ..LossMix::default() },
        loss_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    mrt.check_live_only(false);
    mrt.frame(0.0);
    mrt.update(|_, tx| tx.focus("target", true));
    mrt.frame(1.0 / 60.0);
    let my0 = mrt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap().rect[1];
    {
        let (core, mut app) = mrt.split_mut();
        let (changed, _) = core.physical_focus_lost_shared(&mut app);
        assert!(changed);
    }
    assert_eq!((mrt.state.phys_lost, mrt.state.obs_lost), (1, 1));
    assert!(mrt.kbd.focus_lost_dirty, "committing on_focus_lost must mark focus_lost_dirty");
    assert_eq!(mrt.frame.pending.commit, Commit::Animate, "live_only FocusLost must not snap committing on_focus_lost");
    assert!(mrt.frame.pending.asked_motion);
    mrt.commit.dirty = true;
    let animating = mrt.frame(1.0 / 60.0);
    let my1 = mrt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap().rect[1];
    assert!(
        animating && my1 < my0 + 59.0,
        "mixed FocusLost must animate instead of snapping (my0={my0}, my1={my1})"
    );
}
