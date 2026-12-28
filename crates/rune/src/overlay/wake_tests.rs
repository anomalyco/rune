//! How a hidden or shown overlay wakes for updates, timers, pixels, live edits and its setup
//! waker, and what it builds and draws for them.

use super::*;
use super::tests::present;
use std::time::Duration;

#[test]
fn overlay_pixels_wake_only_while_shown_and_catch_up_on_show() {
    use std::sync::atomic::AtomicUsize;
    fn init() -> crate::Pixels { crate::Pixels::new() }
    fn view(pixels: &crate::Pixels, _: &mut Cx<crate::Pixels>) -> El {
        crate::el().size(4.0, 4.0).pixels(pixels)
    }
    let app = AppSpec::new("pixels overlay", (4.0, 4.0), init, view);
    let spec = OverlaySpec::new("pixels overlay", app.size, view).options(OverlayOptions {
        prewarm: true, keys: KeyPolicy::OnDemand, ..Default::default()
    });
    let pixels = init();
    let (mut overlay, _) = Overlay::new(spec, pixels.clone(), &app);
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = wakes.clone();
    overlay.rt.set_live_waker(Arc::new(move || { count.fetch_add(1, Ordering::Relaxed); }));
    overlay.rt.frame(0.0);
    overlay.dirty = false;
    overlay.resume_live();
    assert!(!overlay.dirty, "the warmed frame already drew the image");
    overlay.rt.set_live_visible(false);
    pixels.set(1, 1, vec![255; 4]);
    assert_eq!(wakes.load(Ordering::Relaxed), 0, "a hidden overlay isn't woken");
    overlay.dirty = false;
    overlay.resume_live();
    assert!(overlay.dirty, "showing draws the image set while hidden");
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    overlay.rt.frame(0.0);
    pixels.set(1, 1, vec![0; 4]);
    pixels.set(1, 1, vec![1; 4]);
    assert_eq!(wakes.load(Ordering::Relaxed), 2, "shown, sets wake it once per frame");
    overlay.rt.frame(0.0);
    overlay.hide();
    pixels.set(1, 1, vec![2; 4]);
    assert_eq!(wakes.load(Ordering::Relaxed), 2, "hidden again, it sleeps");
}

#[test]
fn hidden_overlay_update_wakes_once_without_a_surface() {
    fn view(_: &Vec<f64>, _: &mut Cx<Vec<f64>>) -> El { crate::el() }
    let app = AppSpec { families: ("sans-serif", "monospace"), ..AppSpec::new("timer test", (20.0, 20.0), Vec::<f64>::new, view) };
    let spec = OverlaySpec::new("timer test", (20.0, 20.0), view);
    let (mut overlay, handle) = Overlay::new(spec.options(Default::default()).poll(|seen, now, _| { seen.push(now); false }), Vec::new(), &app);
    // The runtime's virtual clock makes scheduling exact; the host maps it to wall time.
    overlay.rt.wall_start = None;
    handle.update(|_, tx| tx.wake_after(Duration::from_millis(250)));
    let updates = overlay.shared.updates.lock().unwrap().take();
    overlay.apply_wake(false, updates);
    assert_eq!(overlay.rt.state, [0.0]);
    assert_eq!(overlay.rt.wake_deadline(), Some(0.25));
    let start = crate::time::now();
    overlay.rt.wall_start = Some(start);
    assert_eq!(overlay.wake_deadline(), Some(start + Duration::from_millis(250)));
    overlay.wake_due(start + Duration::from_millis(249));
    assert_eq!(overlay.rt.state.len(), 1, "not before the deadline");
    overlay.rt.wall_start = Some(crate::time::now() - Duration::from_millis(250));
    overlay.wake_due(crate::time::now());
    assert_eq!(overlay.rt.state.len(), 2);
    assert!(overlay.rt.state[1] >= 0.25);
    assert_eq!(overlay.wake_deadline(), None);
    overlay.wake_due(crate::time::now());
    assert!(!overlay.draw(), "hidden overlays do not acquire or animate a surface");
    assert_eq!(overlay.rt.state.len(), 2, "no polling after the one wake");
    assert!(overlay.surface.live().is_none() && overlay.gpu.is_none());
}

thread_local! { static BUILDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }

fn counter_view(n: &u32, _: &mut Cx<u32>) -> El {
    BUILDS.set(BUILDS.get() + 1);
    crate::el().child(crate::text(n.to_string()).key("n"))
}

fn counter_text(overlay: &Overlay<u32>) -> Option<String> {
    overlay.rt.elements().into_iter().find(|e| e.key.as_deref() == Some("n")).and_then(|e| e.text)
}

/// A hidden overlay whose state changes ten times a second, from updates and their timers,
/// builds no view and lays nothing out. The frame that shows it builds once, with the
/// latest state.
#[test]
fn a_hidden_overlay_builds_nothing_until_it_shows() {
    let app = AppSpec::new("hidden counter", (200.0, 50.0), || 0, counter_view);
    let (mut overlay, handle) = Overlay::new(OverlaySpec::new("hidden counter", app.size, counter_view).options(Default::default()), 0, &app);
    let start = crate::time::now();
    overlay.rt.wall_start = Some(start);
    present(&mut overlay, start);
    assert_eq!(counter_text(&overlay).as_deref(), Some("0"));
    let (builds, commits) = (BUILDS.get(), overlay.rt.stats.commits);
    for k in 1..=10 {
        handle.update(|n, tx| { *n += 1; tx.wake_after(Duration::from_millis(50)); });
        let requests = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
        let updates = overlay.shared.updates.lock().unwrap().take();
        overlay.apply_wake(requests.woken, updates);
        // Its timer comes due before the next update.
        overlay.rt.wall_start = Some(crate::time::now() - k * Duration::from_millis(100));
        overlay.wake_due(crate::time::now());
    }
    assert_eq!(overlay.rt.state, 10);
    assert_eq!(BUILDS.get() - builds, 0, "no view builds while hidden");
    assert_eq!(overlay.rt.stats.commits, commits, "no layout while hidden");
    assert_eq!(overlay.wake_deadline(), None, "and nothing left to wake it");

    // Shown: `show_fading` settles an unretained overlay and asks for a frame.
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.set_live_visible(true);
    overlay.settle_before_reveal();
    overlay.dirty = true;
    present(&mut overlay, crate::time::now());
    assert_eq!(BUILDS.get() - builds, 1, "the frame that shows it builds once");
    assert_eq!(counter_text(&overlay).as_deref(), Some("10"), "with the latest state");
}

/// Updates that change nothing neither draw a shown overlay nor refresh a hidden one, and
/// still schedule their timers.
#[test]
fn updates_that_change_nothing_leave_an_overlay_alone() {
    let app = AppSpec::new("quiet counter", (200.0, 50.0), || 0, counter_view);
    let (mut overlay, handle) = Overlay::new(OverlaySpec::new("quiet counter", app.size, counter_view).options(Default::default()), 0, &app);
    overlay.rt.wall_start = None;
    overlay.rt.frame(0.0);
    let (builds, commits) = (BUILDS.get(), overlay.rt.stats.commits);
    let apply = |overlay: &mut Overlay<u32>| {
        let requests = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
        let updates = overlay.shared.updates.lock().unwrap().take();
        overlay.apply_wake(requests.woken, updates);
    };
    for visible in [false, true] {
        overlay.presence = if visible { Presence::Shown { occluded: false } } else { Presence::default() };
        for _ in 0..100 {
            overlay.dirty = false;
            handle.update_if(|_, tx| { tx.wake_after(Duration::from_millis(500)); false });
            apply(&mut overlay);
            assert!(!overlay.dirty && !overlay.rt.stale(), "visible {visible}");
        }
    }
    assert_eq!((BUILDS.get() - builds, overlay.rt.stats.commits - commits), (0, 0));
    assert_eq!(overlay.rt.wake_deadline(), Some(0.5));
    handle.update_if(|_, _| false);
    handle.update_if(|n, _| { *n = 3; true });
    apply(&mut overlay);
    assert!(overlay.dirty, "a change in the batch draws");
    // A hidden overlay answers a pop-up menu at once; its callback's change draws.
    overlay.presence = Presence::default();
    overlay.dirty = false;
    overlay.rt.frame(1.0);
    handle.update_if(|_, tx| {
        tx.popup_menu(crate::PopupMenu::new().item(crate::PopupItem::new("a", "A")), (0.0, 0.0), |n: &mut u32, _, _| *n = 7);
        false
    });
    apply(&mut overlay);
    assert_eq!(overlay.rt.state, 7);
    assert!(overlay.dirty);
}

/// A prewarmed overlay keeps its frame ready while hidden, but commits state that changes
/// ten times a second at most every `HIDDEN_REFRESH`. Its reveal commits what's left once.
#[cfg(target_os = "macos")]
#[test]
fn a_hidden_prewarmed_overlay_commits_at_most_every_refresh() {
    use crate::window::HIDDEN_REFRESH;
    let app = AppSpec::new("prewarmed counter", (200.0, 50.0), || 0, counter_view);
    let spec = OverlaySpec::new("prewarmed counter", app.size, counter_view).options(OverlayOptions { prewarm: true, ..Default::default() });
    let (mut overlay, _) = Overlay::new(spec, 0, &app);
    overlay.rt.wall_start = None;
    overlay.warm();
    overlay.dirty = false;
    let start = overlay.clock.last();
    let builds = BUILDS.get();
    let mut pace_wakes = Vec::new();
    for tick in 1..=100 {
        let now = start + tick * Duration::from_millis(10);
        if tick % 10 == 0 {
            overlay.rt.update(|n, _| *n += 1);
            overlay.dirty = true;
            overlay.advance_at(now);
        }
        if let Some(wake) = overlay.wake_deadline().filter(|&wake| wake <= now) {
            pace_wakes.push(wake - start);
            overlay.wake_due(now);
        }
    }
    let hidden = BUILDS.get() - builds;
    let bound = 1 + (Duration::from_secs(1).as_millis() / HIDDEN_REFRESH.as_millis()) as u32;
    assert!((2..=bound).contains(&hidden), "{hidden} builds in a hidden second, want at most {bound}; paced wakes at {pace_wakes:?}");
    assert_eq!(overlay.rt.state, 10);
    assert_ne!(counter_text(&overlay).as_deref(), Some("10"), "the last change waits for the pace or the reveal");
    let before = BUILDS.get();
    overlay.refresh_for_reveal_at(start + Duration::from_millis(1005));
    assert_eq!(BUILDS.get() - before, 1, "the reveal builds once");
    assert_eq!(counter_text(&overlay).as_deref(), Some("10"), "with the latest state");
}

#[test]
fn overlay_poll_inherits_overrides_and_wakes_visible_state_once() {
    #[derive(Default)]
    struct State { polls: usize, value: f32 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::el().child(crate::el().key("value").size(10.0 + s.value, 10.0))
    }
    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        s.polls += 1;
        if s.polls == 1 { tx.wake_after(Duration::from_millis(250)); return false; }
        if s.polls == 2 { s.value = 7.0; tx.instant(); return true; }
        false
    }
    let app = AppSpec { poll: Some(poll), ..AppSpec::new("poll", (30.0, 20.0), State::default, view) };
    let (mut overlay, _) = Overlay::new(OverlaySpec::new("poll", app.size, view), State::default(), &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.wall_start = None;
    assert!(!overlay.rt.frame(0.0));
    assert_eq!(overlay.rt.state.polls, 1);
    assert_eq!(overlay.rt.wake_deadline(), Some(0.25), "false still registers wake_after");
    overlay.dirty = false;
    let start = crate::time::now() - Duration::from_millis(251);
    overlay.rt.wall_start = Some(start);
    overlay.wake_due(start + Duration::from_millis(249));
    assert!(!overlay.dirty);
    overlay.wake_due(crate::time::now());
    assert!(overlay.dirty, "visible wake schedules the frame");
    assert_eq!(overlay.rt.state.polls, 1, "do not poll twice: the drawable frame owns the poll");
    assert!(!overlay.rt.frame(0.0), "true means changed state, not continuous animation");
    assert_eq!(overlay.rt.state.polls, 2);
    assert_eq!(overlay.rt.presented("value").unwrap().0[2], 17.0);
    assert_eq!(overlay.wake_deadline(), None);
    overlay.dirty = false;
    overlay.wake_due(crate::time::now());
    assert!(!overlay.dirty, "no timer or animation means no more scheduled frames");

    let configured = OverlaySpec::new("override", app.size, view).options(Default::default())
        .poll(|s, _, _| { s.polls += 10; false });
    let (mut other, _) = Overlay::new(configured, State::default(), &app);
    other.rt.frame(0.0);
    assert_eq!(other.rt.state.polls, 10, "builder overrides inherited poll");
    assert_eq!(other.wake_deadline(), None);

    fn other_view(_: &u32, _: &mut Cx<u32>) -> El { crate::el() }
    let (mut different, _) = Overlay::new(OverlaySpec::new("different", app.size, other_view), 0_u32, &app);
    assert!(different.rt.poll.is_none(), "never apply a poll to a different state type");
    different.rt.frame(0.0);
    assert_eq!(different.rt.state, 0);
}

#[cfg(feature = "hot")]
#[test]
fn a_live_edit_patch_wakes_a_hidden_overlay_and_its_next_frame_rebuilds_the_view() {
    thread_local! { static BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        crate::memo("body", 0, || { BUILDS.set(BUILDS.get() + 1); crate::el().size(10.0, 10.0) })
    }
    crate::hot::enable_for_tests();
    let app = AppSpec::new("hot", (30.0, 20.0), || 0u8, view);
    let (mut overlay, _) = Overlay::new(OverlaySpec::new("hot", app.size, view).options(Default::default()), 0u8, &app);
    overlay.rt.wall_start = None;
    let (tx, rx) = std::sync::mpsc::channel();
    overlay.connect(Arc::new(move || { tx.send(()).ok(); }), Arc::new(|| {}), Arc::new(|| {}), Rc::default());
    let hub: &'static crate::hot::Hub = Box::leak(Box::default());
    overlay.rt.frame.hot_mut().expect("connect attaches the overlay to live edits").move_to(hub);
    while rx.try_recv().is_ok() {}
    let take = |overlay: &mut Overlay<u8>| (
        std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap()),
        overlay.shared.updates.lock().unwrap().take(),
    );
    let _ = take(&mut overlay);
    overlay.rt.frame(0.0);
    let built = BUILDS.get();
    overlay.rt.invalidate();
    overlay.rt.frame(0.0);
    assert_eq!(BUILDS.get(), built, "an unchanged memo is reused");
    hub.patched();
    rx.recv_timeout(Duration::from_secs(5)).expect("the patch wakes the event loop");
    let (requests, updates) = take(&mut overlay);
    assert!(requests.woken);
    overlay.apply_wake(requests.woken, updates);
    assert!(overlay.dirty && overlay.rt.needs_commit(), "hidden, the patch waits for the frame that shows it");
    overlay.presence = Presence::Shown { occluded: false };
    overlay.advance();
    assert_eq!(BUILDS.get(), built + 1, "that frame rebuilds the memo with the patched code");
}

#[cfg(feature = "hot")]
#[test]
fn a_live_edit_patch_reruns_overlay_setup_before_rebuilding_the_view() {
    #[derive(Default)]
    struct State { setups: usize, seen_in_view: std::cell::Cell<usize> }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.seen_in_view.set(s.setups);
        crate::el().size(10.0, 10.0)
    }
    crate::hot::enable_for_tests();
    let app = AppSpec::new("hot-overlay-setup", (30.0, 20.0), State::default, view);
    let configured = OverlaySpec::new("hot-overlay-setup", app.size, view)
        .options(Default::default())
        .setup(|s, _| s.setups += 1);
    let (mut overlay, _) = Overlay::new(configured, State::default(), &app);
    overlay.rt.wall_start = None;
    overlay.connect(Arc::new(|| {}), Arc::new(|| {}), Arc::new(|| {}), Rc::default());
    let hub: &'static crate::hot::Hub = Box::leak(Box::default());
    overlay.rt.frame.hot_mut().expect("connect attaches overlay to live edits").move_to(hub);
    assert_eq!(overlay.rt.state.setups, 1, "setup runs once on connect");

    overlay.presence = Presence::Shown { occluded: false };
    overlay.advance();
    assert_eq!(overlay.rt.state.setups, 1);
    assert_eq!(overlay.rt.state.seen_in_view.get(), 1);

    hub.patched();
    overlay.advance();
    assert_eq!(overlay.rt.state.setups, 2, "hot patch re-runs overlay setup");
    assert_eq!(overlay.rt.state.seen_in_view.get(), 2, "overlay view sees updated setup state");

    overlay.advance();
    assert_eq!(overlay.rt.state.setups, 2, "later frames do not re-run overlay setup");
}

#[test]
fn overlay_setup_runs_once_with_a_waker_that_redraws_the_overlay() {
    use std::sync::atomic::AtomicUsize;
    #[derive(Default)]
    struct State { setups: usize, polls: usize, cache: Option<crate::image::ImageCache>, icon: Option<crate::image::Image>, saw_icon: std::cell::Cell<bool> }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.saw_icon.set(s.icon.as_ref().is_some_and(|i| i.is_ready()));
        crate::el()
    }
    let app = AppSpec { families: ("sans-serif", "monospace"), ..AppSpec::new("setup", (30.0, 20.0), State::default, view) };
    let configured = OverlaySpec::new("setup", app.size, view).options(Default::default())
        .setup(|s, waker| { s.setups += 1; s.cache = Some(crate::image::ImageCache::new(waker)); })
        .poll(|s, _, _| { s.polls += 1; false });
    let (mut overlay, _) = Overlay::new(configured, State::default(), &app);
    overlay.rt.wall_start = None;
    assert_eq!(overlay.rt.state.setups, 0, "not before the event loop");
    let loop_wakes = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = std::sync::mpsc::channel();
    let counter = loop_wakes.clone();
    let wake: Waker = Arc::new(move || { counter.fetch_add(1, Ordering::SeqCst); tx.send(()).ok(); });
    overlay.connect(wake.clone(), Arc::new(|| {}), Arc::new(|| {}), Rc::default());
    overlay.connect(wake, Arc::new(|| {}), Arc::new(|| {}), Rc::default());
    assert_eq!(overlay.rt.state.setups, 1, "setup runs once");
    while rx.try_recv().is_ok() {}
    let take = |overlay: &mut Overlay<State>| (
        std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap()),
        overlay.shared.updates.lock().unwrap().take(),
    );
    let _ = take(&mut overlay);

    // Hidden: a background decode wakes the loop, and the overlay polls; the view waits
    // for the frame that shows it.
    overlay.advance();
    assert!(!overlay.rt.state.saw_icon.get());
    let state = &mut overlay.rt.state;
    state.icon = Some(state.cache.as_ref().unwrap().rgba(1, 1, vec![20, 40, 60, 255]));
    rx.recv_timeout(Duration::from_secs(5)).expect("the decode wakes the event loop");
    let (requests, updates) = take(&mut overlay);
    assert!(requests.woken);
    overlay.apply_wake(requests.woken, updates);
    assert!(!overlay.rt.state.saw_icon.get(), "a hidden overlay's view doesn't run");
    assert!(overlay.dirty && overlay.rt.needs_commit());
    let polls = overlay.rt.state.polls;
    overlay.presence = Presence::Shown { occluded: false };
    overlay.advance(); // the frame that shows it
    assert!(overlay.rt.state.saw_icon.get(), "shown, the view saw the decoded image");

    // Shown: the next wake schedules a frame that re-runs the view.
    overlay.rt.state.icon = None;
    overlay.rt.invalidate();
    overlay.advance();
    assert!(!overlay.rt.state.saw_icon.get());
    overlay.dirty = false;
    overlay.idle = true;
    let polls_shown = overlay.rt.state.polls;
    let state = &mut overlay.rt.state;
    state.icon = Some(state.cache.as_ref().unwrap().rgba(1, 1, vec![60, 40, 20, 255]));
    rx.recv_timeout(Duration::from_secs(5)).expect("the decode wakes the event loop");
    let (requests, updates) = take(&mut overlay);
    overlay.apply_wake(requests.woken, updates);
    assert!(overlay.dirty, "a shown overlay draws a frame");
    assert_eq!(overlay.rt.state.polls, polls_shown, "the drawn frame owns the poll");
    overlay.advance(); // the drawn frame
    assert!(overlay.rt.state.saw_icon.get(), "the view saw the decoded image");
    assert!(polls >= 1);

    // Wakes before the loop drains them coalesce into one loop wake.
    while rx.try_recv().is_ok() {}
    let before = loop_wakes.load(Ordering::SeqCst);
    let state = &mut overlay.rt.state;
    let cache = state.cache.as_ref().unwrap();
    let a = cache.rgba(1, 1, vec![1, 2, 3, 255]);
    let b = cache.rgba(1, 1, vec![4, 5, 6, 255]);
    assert!(a.wait().is_ok() && b.wait().is_ok());
    rx.recv_timeout(Duration::from_secs(5)).expect("the decodes wake the event loop");
    assert_eq!(loop_wakes.load(Ordering::SeqCst), before + 1, "one loop wake until the overlay takes it");
    assert!(take(&mut overlay).0.woken);
    assert!(loop_wakes.load(Ordering::SeqCst) >= 2);
}

#[test]
fn overlay_poll_wake_polls_without_drawing_and_coalesces() {
    use std::cell::Cell;
    use std::sync::atomic::AtomicUsize;

    struct State {
        polls: u32,
        builds: Cell<u32>,
        report_change: bool,
        arm_timer: bool,
    }
    fn init() -> State {
        State { polls: 0, builds: Cell::new(0), report_change: false, arm_timer: false }
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.builds.set(s.builds.get() + 1);
        crate::el().size(40.0, 20.0)
    }
    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        s.polls += 1;
        if std::mem::take(&mut s.arm_timer) {
            tx.wake_after(Duration::from_millis(250));
        }
        std::mem::take(&mut s.report_change)
    }

    let app = AppSpec::new("poll wake", (40.0, 20.0), init, view);
    let spec = OverlaySpec::new("poll wake", app.size, view).options(Default::default()).poll(poll);
    let (mut overlay, handle) = Overlay::new(spec, init(), &app);
    let loop_wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&loop_wakes);
    *overlay.shared.core.wake.lock().unwrap() = Some(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
    }));

    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.wall_start = None;
    let start = crate::time::now();
    present(&mut overlay, start);
    let builds = overlay.rt.state.builds.get();
    let commits = overlay.rt.stats.commits;
    let polls = overlay.rt.state.polls;

    // Repeated poll wakes before the loop drains coalesce into one loop wake and never set `woken`.
    handle.shared.core.wake_poll();
    handle.shared.core.wake_poll();
    assert_eq!(loop_wakes.load(Ordering::SeqCst), 1);
    let req = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
    assert!(req.poll && !req.woken && req.has_pending());

    // Resting shown overlay: polls immediately, schedules `wake_after`, and does not dirty/rebuild.
    overlay.rt.state.arm_timer = true;
    overlay.apply_wake(req.woken, Vec::new());
    overlay.apply_poll_wake();
    assert_eq!(overlay.rt.state.polls, polls + 1);
    assert!(!overlay.dirty, "poll returning false must not mark the overlay dirty");
    assert!(!overlay.rt.needs_commit(), "poll returning false must not invalidate the overlay");
    assert_eq!(overlay.rt.state.builds.get(), builds, "overlay view must not rebuild");
    assert_eq!(overlay.rt.stats.commits, commits, "overlay must not commit a frame");
    assert_eq!(overlay.rt.wake_deadline(), Some(overlay.rt.clock() + 0.25));

    // Awaiting the overlay's own Wayland layer-shell frame callback: still polls immediately
    // without dirtying the overlay for a follow-up redraw.
    overlay.layer_frame_pending = true;
    overlay.apply_poll_wake();
    assert_eq!(overlay.rt.state.polls, polls + 2);
    assert!(!overlay.dirty);
    assert_eq!(overlay.rt.state.builds.get(), builds);
    overlay.layer_frame_pending = false;

    // When `poll` reports a visible change, the overlay is marked dirty to draw normally.
    overlay.rt.state.report_change = true;
    overlay.apply_poll_wake();
    assert_eq!(overlay.rt.state.polls, polls + 3);
    assert!(overlay.dirty && overlay.rt.needs_commit());

    // Closed overlays ignore further poll wakes.
    handle.close();
    let after_close = loop_wakes.load(Ordering::SeqCst);
    handle.shared.core.wake_poll();
    assert_eq!(loop_wakes.load(Ordering::SeqCst), after_close);
}
