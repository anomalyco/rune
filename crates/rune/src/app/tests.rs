use super::*;
use crate::el::{El, Shell, el};

use crate::runtime::{Cx, Env, Runtime};
use std::sync::atomic::{AtomicUsize, Ordering};

fn spec() -> AppSpec<u32> {
    AppSpec::new("test", (100.0, 100.0), || 0, |_: &u32, _: &mut Cx<u32>| el())
}

#[test]
fn a_named_web_canvas_sits_inline_unless_it_covers_the_viewport() {
    assert!(!App::new(spec()).web_inline(), "Rune's own canvas covers the viewport");
    assert!(!App::new(spec()).full_viewport().web_inline());
    assert!(App::new(spec()).canvas_id("view").web_inline(), "canvas_id alone stays inline");
    assert!(App::new(spec()).canvas_id("view").fit_content_height().web_inline());
    assert!(!App::new(spec()).canvas_id("route").full_viewport().web_inline());
    assert!(App::new(spec()).canvas_id("view").full_viewport().fit_content_height().web_inline(),
        "sizing to content wins over covering the viewport");
}

#[test]
fn window_panel_placement_and_pixel_position_are_last_request_wins() {
    let app = App::new(spec());
    let handle = app.handle();
    handle.set_position((10, 20));
    handle.place(crate::DisplayTarget::Primary, crate::OverlayPlacement::FullScreen);
    let q = app.shared.take();
    assert!(q.position.is_none());
    assert_eq!(q.place.as_ref().unwrap().placement, crate::OverlayPlacement::FullScreen);
    handle.place(crate::DisplayTarget::Primary, crate::OverlayPlacement::FullScreen);
    handle.set_position((-10, 20));
    let q = app.shared.take();
    assert!(q.place.is_none());
    assert_eq!(q.position, Some((-10, 20)));
}

#[test]
fn window_panel_focus_is_local_deduplicated_and_runs_without_frames() {
    let mut rt = Runtime::new(Vec::new(), |_: &Vec<bool>, _: &mut Cx<Vec<bool>>| el(), (100.0, 100.0), Env::default());
    rt.hooks.on_focus = Some(|seen, focused, tx| { seen.push(focused); if !focused { tx.close_window(); } });
    let mut other = Runtime::new(Vec::new(), |_: &Vec<bool>, _: &mut Cx<Vec<bool>>| el(), (100.0, 100.0), Env::default());
    other.hooks.on_focus = rt.hooks.on_focus;
    rt.window_focus(true);
    rt.window_focus(true);
    rt.window_focus(false);
    rt.window_focus(false);
    assert_eq!(rt.state, [true, false]);
    assert_eq!(rt.shell_request, Some(Shell::Close));
    assert!(other.state.is_empty());
    other.window_focus(false);
    assert_eq!(other.state, [false]);
    other.hooks.on_focus = None;
    other.frame(0.0);
    assert!(!other.stale());
    other.window_focus(true);
    assert!(!other.stale(), "focus on a committed view without on_window_focus asks for no extra frame");
}

#[test]
fn handles_report_the_window_the_host_publishes() {
    let app = App::new(spec());
    let handle = app.handle();
    assert!(!handle.is_visible() && handle.window_error().is_none());
    app.shared.visible.store(true, Ordering::Release);
    *app.shared.window_error.lock().unwrap() = Some("no GPU adapter".into());
    assert!(handle.is_visible());
    assert_eq!(handle.window_error().as_deref(), Some("no GPU adapter"));
}

#[test]
fn handles_cross_threads_whatever_the_state() {
    fn send_sync<T: Send + Sync + Clone>() {}
    send_sync::<AppHandle<std::rc::Rc<()>>>();
}

#[test]
fn init_closures_replace_the_spec_init_and_scenes_apply_on_top() {
    let mut spec = spec();
    spec.scenes = &[("big", |n| *n += 100)];
    let captured = 7;
    let (_, state, _, _) = App::new(spec).init(move || captured).into_parts(Some("big"));
    assert_eq!(*state, 107);
    let (_, state, _, _) = App::new(self::spec()).into_parts(None);
    assert_eq!(*state, 0);
}

/// The state is boxed when `init` returns it and the runtime is built in its own allocation, so
/// an unoptimised build's launch frames don't grow with the state (a large one overflowed Windows'
/// 1 MB main-thread stack). Optimised builds elide the moves, so debug only.
#[cfg(debug_assertions)]
#[test]
fn a_large_state_launches_on_a_1_mb_stack() {
    struct Big {
        bytes: [u8; 256 * 1024],
    }
    let launch = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let spec = AppSpec::new("big", (100.0, 60.0), || Big { bytes: [1; 256 * 1024] }, |_: &Big, _: &mut Cx<Big>| el());
            let (spec, state, _, runtime) = App::new(spec).into_parts(None);
            let rt = crate::tooling::runtime_for_configured(&spec, state, spec.size, Env::new(true, 1.0), std::sync::Arc::new(|| {}), Some(runtime));
            rt.state.bytes.iter().map(|&b| usize::from(b)).sum::<usize>()
        })
        .expect("spawn the launch thread");
    assert_eq!(launch.join().expect("the launch finishes"), 256 * 1024);
}

#[test]
fn handle_requests_queue_before_the_loop_and_wake_it_after() {
    let app = App::new(spec()).windowless();
    assert!(!app.open && app.keep_running);
    let handle = app.handle();
    let other = handle.clone();
    std::thread::spawn(move || {
        other.update(|n, _| *n += 1);
        other.activate("token");
    })
    .join()
    .unwrap();
    handle.update(|n, _| *n *= 10);
    handle.close();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    app.shared.connect(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        1,
        "connecting wakes once for queued requests"
    );
    let requests = app.shared.take();
    assert_eq!(
        requests.window,
        Some(WindowRequest::Close),
        "window requests collapse to the latest"
    );
    assert!(requests.quit.is_none());
    let mut n = 0;
    for f in requests.updates {
        f(&mut n, &mut Tx::default());
    }
    assert_eq!(n, 10, "updates apply in call order");
    handle.activate("");
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    assert_eq!(
        app.shared.take().window,
        Some(WindowRequest::Open(None)),
        "an empty token is no token"
    );
}

#[test]
fn a_window_an_update_opens_applies_in_the_same_drain() {
    let app = App::new(spec()).windowless();
    let handle = app.handle();
    let inner = handle.clone();
    handle.update(move |n, _| {
        *n += 1;
        inner.open();
        inner.update(|n, _| *n += 10);
    });
    let mut n = 0;
    let requests = app.shared.drain(|f| { f(&mut n, &mut Tx::default()); });
    assert_eq!(n, 1);
    assert_eq!(requests.window, Some(WindowRequest::Open(None)), "the open applies this turn");
    let next = app.shared.take();
    assert_eq!(next.updates.len(), 1, "an update's own update waits for the next turn");
    assert!(next.window.is_none());
}

#[test]
fn tray_requests_keep_show_focus_and_geometry_together() {
    let app = App::new(spec()).windowless();
    let handle = app.handle();
    std::thread::spawn(move || {
        handle.set_position((10, 20));
        handle.hide();
        handle.set_position((-300, 40));
        handle.show();
        handle.focus();
    }).join().unwrap();
    let requests = app.shared.take();
    assert_eq!(requests.window, Some(WindowRequest::Show), "focus must not overwrite show");
    assert_eq!(requests.activation, Some(Activation::Focus));
    assert_eq!(requests.position, Some((-300, 40)));
    let drained = app.shared.take();
    assert!(drained.activation.is_none() && drained.window.is_none() && drained.position.is_none());
}

#[test]
fn updates_commit_on_the_next_frame_and_carry_shell_requests() {
    fn view(n: &u32, _: &mut Cx<u32>) -> El {
        crate::el::row().child(el().key("box").size(10.0 + *n as f32, 10.0))
    }
    let mut rt = Runtime::new(
        0u32,
        view,
        (200.0, 200.0),
        Env {
            system_dark: true,
            scale: 1.0,
        },
    );
    rt.frame(0.0);
    rt.update(|n, tx| {
        *n = 30;
        tx.instant();
    });
    assert!(rt.shell_request.is_none());
    rt.frame(1.0 / 120.0);
    let b = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("box"))
        .unwrap();
    assert_eq!(b.rect[2], 40.0, "the update's instant commit lands at once");
    rt.update(|_, tx| tx.close_window());
    rt.update(|_, tx| tx.quit());
    rt.update(|_, tx| tx.close_window());
    assert_eq!(rt.shell_request.take(), Some(Shell::Quit), "quit outranks close");
}

#[test]
fn minimize_reaches_the_shell_from_handlers_updates_and_handles() {
    let mut rt = Runtime::new(0u32, |_: &u32, _: &mut Cx<u32>| el(), (100.0, 100.0), Env::default());
    rt.hooks.on_focus = Some(|_, focused, tx| if !focused { tx.minimize(); });
    rt.window_focus(true);
    assert!(!rt.host.minimize.latched());
    rt.window_focus(false);
    assert!(rt.host.minimize.field() && rt.shell_request.is_none(), "a handler's minimize is latched for the shell");
    rt.ignore_minimize("a test");
    assert!(!rt.host.minimize.latched(), "a shell that can't minimize takes the request");
    rt.update(|_, tx| tx.minimize());
    assert!(rt.host.minimize.field());
    let app = App::new(spec());
    app.handle().minimize();
    let requests = app.shared.take();
    assert!(requests.activation == Some(Activation::Minimize) && requests.window.is_none());
}

#[test]
fn a_handles_minimize_and_focus_are_last_wins_and_hide_close_or_open_cancel_it() {
    let app = App::new(spec());
    let h = app.handle();
    let after = |calls: &dyn Fn()| { calls(); let r = app.shared.take(); (r.window_requests.window, r.window_requests.activation) };
    assert_eq!(after(&|| { h.focus(); h.minimize(); }), (None, Some(Activation::Minimize)), "focus then minimize stays minimized");
    assert_eq!(after(&|| { h.minimize(); h.focus(); }), (None, Some(Activation::Focus)));
    assert_eq!(after(&|| { h.show(); h.minimize(); }), (Some(WindowRequest::Show), Some(Activation::Minimize)), "shows, then minimizes");
    assert_eq!(after(&|| { h.minimize(); h.show(); }), (Some(WindowRequest::Show), Some(Activation::Minimize)));
    assert_eq!(after(&|| { h.minimize(); h.hide(); }), (Some(WindowRequest::Hide), None));
    assert_eq!(after(&|| { h.minimize(); h.close(); }), (Some(WindowRequest::Close), None));
    assert_eq!(after(&|| { h.minimize(); h.open(); }), (Some(WindowRequest::Open(None)), None), "open restores");
    assert_eq!(after(&|| { h.focus(); h.open(); }), (Some(WindowRequest::Open(None)), Some(Activation::Focus)), "open leaves a focus asked first");
    assert_eq!(after(&|| { h.focus(); h.hide(); }), (Some(WindowRequest::Hide), Some(Activation::Focus)));
    assert_eq!(after(&|| { h.minimize(); h.show(); h.focus(); }), (Some(WindowRequest::Show), Some(Activation::Focus)));
}

#[test]
fn a_standard_close_or_minimize_key_acts_only_when_no_handler_takes_it() {
    use crate::runtime::Unhandled;
    use crate::{Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode as Code};
    let cmd = Mods { cmd: true, ..Mods::default() };
    let press = |rt: &mut Runtime<u32>, code, c, then| {
        rt.physical_then(PhysicalInput::Key { key: code, mods: cmd, pressed: true, repeat: false, text: None, consumed_mods: Default::default() },
            Some(KeyEvent { key: Key::Command(c), mods: cmd }), None, Some(then));
        rt.frame(0.0);
    };
    let mut rt = Runtime::new(0u32, |_: &u32, _: &mut Cx<u32>| el(), (100.0, 100.0), Env::default());
    press(&mut rt, Code::KeyW, 'w', Unhandled::Close);
    assert!(rt.take_user_close_request(), "an unhandled ⌘W requests a user close like the close button");
    assert_eq!(rt.shell_request, None, "an unhandled ⌘W must not bypass on_close_request via Shell::Close");
    press(&mut rt, Code::KeyM, 'm', Unhandled::Minimize);
    assert!(rt.minimize_step(crate::window::MinimizeEvent::Taken) && rt.shell_request.is_none());
    rt.on_key = Some(|n, ev, _| { *n += 1; ev.is_command('w') });
    press(&mut rt, Code::KeyW, 'w', Unhandled::Close);
    assert_eq!((rt.state, rt.shell_request, rt.take_user_close_request()), (1, None, false), "the app's own ⌘W wins, once");
    press(&mut rt, Code::KeyM, 'm', Unhandled::Minimize);
    assert_eq!(rt.state, 2, "the app saw ⌘M first");
    assert!(rt.host.minimize.latched(), "and didn't take it");
}

thread_local! { static BUILDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }

fn counted(n: &u32, _: &mut Cx<u32>) -> El {
    BUILDS.set(BUILDS.get() + 1);
    crate::el::row().child(el().key("box").size(10.0 + *n as f32, 10.0))
}

fn drain(rt: &mut Runtime<u32>, app: &App<u32>) -> bool {
    let mut updated = false;
    for f in app.shared.take().updates { updated |= rt.update_if(f); }
    updated
}

#[test]
fn updates_that_change_nothing_build_nothing() {
    let app = App::new(AppSpec::new("t", (100.0, 100.0), || 0, counted));
    let handle = app.handle();
    let mut rt = Runtime::new(0u32, counted, (100.0, 100.0), Env::default());
    rt.frame(0.0);
    let (builds, commits) = (BUILDS.get(), rt.stats.commits);
    for _ in 0..100 {
        handle.update_if(|_, _| false);
        assert!(!drain(&mut rt, &app));
        assert!(!rt.stale(), "nothing to redraw");
        rt.frame(1.0 / 120.0);
    }
    assert_eq!((BUILDS.get() - builds, rt.stats.commits - commits), (0, 0));

    handle.update_if(|_, _| false);
    handle.update_if(|n, tx| { *n = 5; tx.instant(); true });
    handle.update_if(|_, _| false);
    assert!(drain(&mut rt, &app), "one change in the batch commits it");
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(BUILDS.get() - builds, 1, "once");
    assert_eq!(rt.elements().into_iter().find(|e| e.key.as_deref() == Some("box")).unwrap().rect[2], 15.0);

    handle.update(|_, _| {});
    assert!(drain(&mut rt, &app), "`update` always counts as a change");
    rt.frame(1.0 / 120.0);
    assert_eq!(BUILDS.get() - builds, 2);
}

#[test]
fn an_update_that_changes_nothing_still_delivers_its_requests() {
    let mut rt = Runtime::new(0u32, counted, (100.0, 100.0), Env::default());
    rt.frame(0.0);
    assert!(!rt.update_if(|_, tx| { tx.copy("hello"); tx.wake_after(std::time::Duration::from_millis(500)); false }));
    assert!(!rt.stale());
    assert_eq!(rt.copy_request.as_deref(), Some("hello"));
    assert_eq!(rt.wake_deadline(), None, "left for the next frame, as `update` leaves it");
    rt.schedule_pending_wakes();
    assert_eq!(rt.wake_deadline(), Some(rt.clock + 0.5), "or scheduled by a host that runs none");
    assert!(!rt.update_if(|_, tx| { tx.quit(); false }));
    assert_eq!(rt.shell_request, Some(Shell::Quit));
}

/// A `wake_after(ZERO)` from an update that changed nothing, in a batch that still draws,
/// asks for the frame after, as `update`'s does: the frame doesn't spend it before polling.
#[test]
fn an_unchanging_updates_next_frame_timer_survives_a_frame() {
    let run = |changed: bool| {
        let mut rt = Runtime::new(0u32, counted, (100.0, 100.0), Env::default());
        rt.frame(0.0);
        rt.update_if(move |_, tx| { tx.wake_after(std::time::Duration::ZERO); changed });
        rt.update(|n, _| *n += 1);
        rt.frame(1.0);
        rt.wake_deadline()
    };
    assert!(run(true).is_some());
    assert_eq!(run(false), run(true));
}

#[test]
fn a_hidden_window_drains_its_inbox_on_wake_and_shows_it_when_reopened() {
    #[derive(Default)]
    struct Lock { inbox: Option<std::sync::mpsc::Receiver<u32>>, locked: u32 }
    fn view(s: &Lock, _: &mut Cx<Lock>) -> El {
        crate::el::row().child(el().key("box").size(10.0 + s.locked as f32, 10.0))
    }
    let mut rt = Runtime::new(Lock::default(), view, (200.0, 200.0), Env { system_dark: true, scale: 1.0 });
    rt.poll = Some(|s: &mut Lock, _, tx: &mut Tx| {
        let Some(n) = s.inbox.as_ref().and_then(|inbox| inbox.try_iter().last()) else { return false };
        s.locked = n;
        tx.wake_after(std::time::Duration::from_secs(60));
        true
    });
    rt.wall_start = Some(crate::time::now());
    let (send, inbox) = std::sync::mpsc::channel();
    rt.state.inbox = Some(inbox);
    rt.frame(0.0);
    let width = |rt: &Runtime<Lock>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("box")).unwrap().rect[2];
    assert_eq!(width(&rt), 10.0);

    // Hidden from here: something queues a lock and wakes the loop.
    send.send(30).unwrap();
    assert!(rt.poll_hidden(), "a hidden launcher renders when poll reports a change");
    assert!(!rt.poll_hidden());
    assert_eq!(rt.state.locked, 30, "poll drained the inbox without a frame");
    assert_eq!(width(&rt), 10.0, "nothing laid out, animated or presented while hidden");
    assert!(rt.wake_deadline().is_some(), "poll's own timers still schedule while hidden");

    // `show` lands everything on its first frame.
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    assert_eq!(width(&rt), 40.0);
}

/// An update's `wake_after`, delivered while no frame draws (hidden, covered, asleep or
/// minimised), arms its timer on the next hidden poll.
#[test]
fn an_update_arriving_without_frames_arms_its_timer() {
    let mut rt = Runtime::new(0_u32, |_: &u32, _: &mut Cx<u32>| el(), (100.0, 100.0), Env { system_dark: true, scale: 1.0 });
    rt.poll = Some(|polls: &mut u32, _, _: &mut Tx| { *polls += 1; false });
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), None);
    rt.update(|_, tx| tx.wake_after(std::time::Duration::from_secs(5)));
    rt.poll_hidden();
    let deadline = rt.wake_deadline().expect("the update's timer is armed without a frame");
    assert!((4.9..5.5).contains(&deadline), "it counts from the update: {deadline}");
    rt.frame(0.0);
    assert_eq!(rt.wake_deadline(), Some(deadline), "and the next frame doesn't arm it twice");
}

/// A hidden host's due timer runs `poll` and spends the timer without building the view,
/// poll or not. The view waits, dirty, for the frame that shows the host.
#[test]
fn a_hidden_timer_polls_without_building_the_view() {
    use std::time::Duration;
    for with_poll in [true, false] {
        let mut rt = Runtime::new(0_u32, |_: &u32, _: &mut Cx<u32>| el(), (100.0, 100.0), Env { system_dark: true, scale: 1.0 });
        if with_poll { rt.poll = Some(|polls: &mut u32, _, _: &mut Tx| { *polls += 1; true }); }
        let t0 = crate::time::now();
        rt.wall_start = Some(t0);
        rt.frame(0.0);
        let commits = rt.stats.commits;
        rt.update(|_, tx| tx.wake_after(Duration::from_millis(10)));
        assert_eq!(rt.hidden_wake(), with_poll);
        assert!(rt.wake_deadline().is_some());
        rt.wall_start = Some(t0 - Duration::from_secs(1));
        assert_eq!(rt.hidden_wake(), with_poll);
        assert_eq!(rt.wake_deadline(), None, "the due timer is spent, so it doesn't wake the host again");
        assert_eq!(rt.stats.commits, commits, "no view or layout while hidden");
        assert!(rt.needs_commit());
        rt.frame(0.0);
        assert_eq!(rt.stats.commits, commits + 1, "the frame that shows it builds once");
    }
}

#[test]
fn app_handle_set_color_scheme_coalesces_wakes_and_takes_independently() {
    let app = App::new(spec());
    let handle = app.handle();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    app.shared.connect(Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); }));
    let before = wakes.load(Ordering::Relaxed);

    handle.set_color_scheme(crate::ColorScheme::Light);
    handle.set_color_scheme(crate::ColorScheme::Dark);
    assert_eq!(wakes.load(Ordering::Relaxed), before + 2);
    assert_eq!(app.shared.take().color_scheme, Some(crate::ColorScheme::Dark));
    assert_eq!(app.shared.take().color_scheme, None);

    // Startup take_color_scheme consumes only color_scheme and keeps other queued requests.
    handle.set_color_scheme(crate::ColorScheme::System);
    handle.set_position((12, 34));
    assert_eq!(app.shared.core.take_color_scheme(), Some(crate::ColorScheme::System));
    assert_eq!(app.shared.core.take_color_scheme(), None);
    let rest = app.shared.take();
    assert_eq!(rest.color_scheme, None);
    assert_eq!(rest.position, Some((12, 34)));
}

#[test]
fn app_handle_activate_token_takes_before_create_without_dropping_other_requests() {
    let app = App::new(spec());
    let handle = app.handle();

    // Multiple activate() calls coalesce (last-wins) and coexist with unrelated requests.
    handle.activate("stale-token");
    handle.activate("forwarded-xdg-token");
    handle.set_position((12, 34));
    handle.set_color_scheme(crate::ColorScheme::Dark);
    handle.focus();
    handle.update(|n, _| *n += 1);

    assert_eq!(app.shared.core.take_activation_token().as_deref(), Some("forwarded-xdg-token"));
    // Second call does not double-consume.
    assert_eq!(app.shared.core.take_activation_token(), None);

    // WindowRequest::Open(Some(_)) was cleared so startup drain() will not run a redundant open(),
    // while every other queued request and update stays intact.
    let rest = app.shared.take();
    assert_eq!(rest.window, None);
    assert_eq!(rest.position, Some((12, 34)));
    assert_eq!(rest.color_scheme, Some(crate::ColorScheme::Dark));
    assert_eq!(rest.activation, Some(Activation::Focus));
    assert_eq!(rest.updates.len(), 1);

    // Non-token window requests (open, empty activate, show, hide, close) remain untouched.
    for (queue, expected) in [
        ((&|| handle.open()) as &dyn Fn(), WindowRequest::Open(None)),
        (&|| handle.activate(""), WindowRequest::Open(None)),
        (&|| handle.show(), WindowRequest::Show),
        (&|| handle.hide(), WindowRequest::Hide),
        (&|| handle.close(), WindowRequest::Close),
        (&|| { handle.activate("overridden-token"); handle.hide(); }, WindowRequest::Hide),
        (&|| { handle.activate("overridden-token"); handle.close(); }, WindowRequest::Close),
    ] {
        queue();
        assert_eq!(app.shared.core.take_activation_token(), None);
        assert_eq!(app.shared.take().window, Some(expected));
    }
}

#[test]
fn on_display_close_stores_once_hook_and_replaces_previous() {
    let ran = Arc::new(AtomicUsize::new(0));
    let first_ran = ran.clone();
    let second_ran = ran.clone();
    let owned = String::from("foreign-proxy");
    let mut app = App::new(spec())
        .on_display_close(move || { first_ran.fetch_add(1, Ordering::Relaxed); })
        .on_display_close(move || {
            drop(owned);
            second_ran.fetch_add(10, Ordering::Relaxed);
        });
    let hook = app.on_display_close.take().expect("hook registered");
    assert!(app.on_display_close.is_none());
    hook();
    assert_eq!(ran.load(Ordering::Relaxed), 10);
}

#[test]
fn on_close_request_defaults_to_none_and_keeps_on_close_independent() {
    let default_app = App::new(spec());
    assert!(default_app.on_close_request.is_none());
    assert!(default_app.on_close.is_none());

    let app = App::new(spec())
        .on_close_request(|_, _| crate::CloseResponse::Defer)
        .on_close_request(|n, _| {
            *n += 1;
            crate::CloseResponse::Close
        })
        .on_close(|n, _| { *n += 10; });
    assert!(app.on_close_request.is_some());
    assert!(app.on_close.is_some());
    let mut rt = Runtime::new(0u32, |_: &u32, _: &mut Cx<u32>| el(), (100.0, 100.0), Env::default());
    let mut resp = crate::CloseResponse::Defer;
    let f = app.on_close_request.unwrap();
    rt.update(|s, tx| resp = f(s, tx));
    assert_eq!(resp, crate::CloseResponse::Close);
    assert_eq!(rt.state, 1);
}

#[test]
fn on_quit_request_defaults_to_none_and_keeps_on_close_request_and_on_quit_independent() {
    let default_app = App::new(spec());
    assert!(default_app.on_quit_request.is_none());
    assert!(default_app.on_quit.is_none());

    let app = App::new(spec())
        .on_close_request(|_, _| crate::CloseResponse::Defer)
        .on_quit_request(|_, _| crate::QuitResponse::Defer)
        .on_quit_request(|n, _| {
            *n += 1;
            crate::QuitResponse::Quit
        })
        .on_quit(|n, _| { *n += 10; });
    assert!(app.on_close_request.is_some());
    assert!(app.on_quit_request.is_some());
    assert!(app.on_quit.is_some());
    let mut rt = Runtime::new(0u32, |_: &u32, _: &mut Cx<u32>| el(), (100.0, 100.0), Env::default());
    let mut resp = crate::QuitResponse::Defer;
    let hook = app.on_quit_request.unwrap();
    rt.update(|s, tx| resp = hook.call(s, crate::QuitReason::User, tx));
    assert_eq!(resp, crate::QuitResponse::Quit);
    assert_eq!(rt.state, 1);
}

#[test]
fn task_pool_keep_threads_defaults_to_two_and_updates_pool() {
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::task::set_keep_threads(self.0);
        }
    }

    let initial = crate::task::keep_threads();
    let _restore = Restore(initial);
    assert_eq!(initial, 2);

    let _app = App::new(spec()).task_pool_keep_threads(0);
    assert_eq!(crate::task::keep_threads(), 0);

    let _app = App::new(spec()).task_pool_keep_threads(4);
    assert_eq!(crate::task::keep_threads(), 4);
}

#[test]
fn clipboard_keep_alive_defaults_to_none_and_updates_worker() {
    use std::time::Duration;

    struct Restore(Option<Duration>);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::clipboard::set_keep_alive(self.0);
        }
    }

    let initial = crate::clipboard::keep_alive();
    let _restore = Restore(initial);
    assert_eq!(initial, None);

    let _app = App::new(spec()).clipboard_keep_alive(Some(Duration::from_secs(10)));
    assert_eq!(crate::clipboard::keep_alive(), Some(Duration::from_secs(10)));

    let _app = App::new(spec()).clipboard_keep_alive(None);
    assert_eq!(crate::clipboard::keep_alive(), None);
}

#[test]
fn closure_init_moves_non_copy_handle_into_runtime_state() {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    // Non-Copy, non-Default handle paired with a pre-launch gate and log, mirroring
    // pre-App::run() instrumentation handles moved directly into initial state S.
    struct Handle {
        label: String,
        events: Arc<Mutex<Vec<String>>>,
        gate: crate::FrameGate,
    }
    struct State {
        handle: Handle,
        bonus: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::el::row().child(el().key("panel").size(10.0 + s.bonus as f32, 10.0))
    }

    fn setup(s: &mut State, _: crate::Waker) {
        s.handle.events.lock().unwrap().push(format!("setup:{}", s.handle.label));
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let gate = crate::FrameGate::new(true);
    let handle = Handle {
        label: "perf".to_owned(),
        events: Arc::clone(&events),
        gate: gate.clone(),
    };
    let invoked = Arc::new(AtomicBool::new(false));
    let invoked_init = Arc::clone(&invoked);

    let spec = AppSpec::<State> {
        scenes: &[("boost", |s| s.bonus += 5)],
        setup: Some(setup),
        ..AppSpec::without_init("ClosureInit", (200.0, 120.0), view)
    };

    let app = spec
        .with_init(move || {
            invoked_init.store(true, Ordering::SeqCst);
            State { handle, bonus: 3 }
        })
        .on_frame_observation_when(gate, |_| {});

    assert!(!invoked.load(Ordering::SeqCst), "init closure must wait until runtime startup");

    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    assert!(invoked.load(Ordering::SeqCst), "headless_runtime must invoke the init closure");
    assert_eq!(rt.state.handle.label, "perf");
    assert!(rt.state.handle.gate.enabled());
    assert_eq!(events.lock().unwrap().as_slice(), ["setup:perf"]);

    rt.frame(0.0);
    let panel = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("panel"))
        .expect("panel element rendered");
    assert_eq!(panel.rect[2], 13.0);

    // Invalid --scene fails before invoking the init closure; valid --scene applies on top.
    let err_invoked = Arc::new(AtomicBool::new(false));
    let err_flag = Arc::clone(&err_invoked);
    let err_spec = AppSpec::<State> {
        scenes: &[("boost", |s| s.bonus += 5)],
        ..AppSpec::without_init("ClosureErr", (200.0, 120.0), view)
    };
    let err = App::new_with(err_spec, move || {
        err_flag.store(true, Ordering::SeqCst);
        State {
            handle: Handle {
                label: "unused".to_owned(),
                events: Arc::new(Mutex::new(Vec::new())),
                gate: crate::FrameGate::new(false),
            },
            bonus: 0,
        }
    })
    .try_into_parts(Some("missing"));
    assert!(err.is_err());
    assert!(!err_invoked.load(Ordering::SeqCst), "invalid --scene must fail before invoking init");

    let ok_spec = AppSpec::<State> {
        scenes: &[("boost", |s| s.bonus += 5)],
        ..AppSpec::without_init("ClosureScene", (200.0, 120.0), view)
    };
    let moved_handle = Handle {
        label: "scene".to_owned(),
        events: Arc::new(Mutex::new(Vec::new())),
        gate: crate::FrameGate::new(true),
    };
    let (_, state, _, _) = App::new_with(ok_spec, move || State { handle: moved_handle, bonus: 4 })
        .try_into_parts(Some("boost"))
        .expect("valid scene resolves");
    assert_eq!(state.handle.label, "scene");
    assert_eq!(state.bonus, 9);
}

#[test]
fn with_state_and_window_spec_init_move_non_copy_state_and_apply_scenes() {
    use std::sync::atomic::AtomicBool;

    struct Token(String);

    let spec_from_spec = AppSpec::<Token> {
        scenes: &[("tag", |t| t.0.push_str("-scene"))],
        ..AppSpec::without_init("WithState", (120.0, 80.0), |_: &Token, _: &mut Cx<Token>| el())
    };
    let (_, state, _, _) = spec_from_spec
        .with_state(Token("owned".to_owned()))
        .into_parts(Some("tag"));
    assert_eq!(state.0, "owned-scene");

    let spec_from_app = AppSpec::<Token> {
        scenes: &[("tag", |t| t.0.push_str("-app"))],
        ..AppSpec::without_init("AppWithState", (120.0, 80.0), |_: &Token, _: &mut Cx<Token>| el())
    };
    let (_, app_state, _, _) = App::new(spec_from_app)
        .with_state(Token("seeded".to_owned()))
        .into_parts(Some("tag"));
    assert_eq!(app_state.0, "seeded-app");

    let invoked = Arc::new(AtomicBool::new(false));
    let invoked_win = Arc::clone(&invoked);
    let token = Token("window-handle".to_owned());
    let win = crate::WindowSpec::new(
        "panel",
        AppSpec::<Token> {
            scenes: &[("tag", |t| t.0.push_str("-win"))],
            ..AppSpec::without_init("WindowInit", (120.0, 80.0), |_: &Token, _: &mut Cx<Token>| el())
        },
    )
    .init(move || {
        invoked_win.store(true, Ordering::SeqCst);
        token
    });
    assert!(!invoked.load(Ordering::SeqCst), "WindowSpec::init must stay lazy until startup");
    let (_, win_state, _, _) = win.app.into_parts(Some("tag"));
    assert!(invoked.load(Ordering::SeqCst));
    assert_eq!(win_state.0, "window-handle-win");
}

#[test]
fn app_spec_struct_literals_and_fn_pointer_init_remain_compatible() {
    fn make_state() -> u32 { 11 }
    fn view(_: &u32, _: &mut Cx<u32>) -> El { el() }

    let full = AppSpec {
        title: "Literal",
        size: (320.0, 200.0),
        min_size: Some((160.0, 120.0)),
        init: make_state,
        view,
        scenes: &[("plus", |n| *n += 31)],
        fonts: &[],
        families: ("Inter", "ui-monospace"),
        setup: None,
        poll: None,
        on_key: None,
    };
    assert_eq!((full.init)(), 11);
    assert_eq!(crate::tooling::initial_state(&full, Some("plus")), 42);
    let (_, state, _, _) = App::new(full).into_parts(Some("plus"));
    assert_eq!(*state, 42);

    let updated = AppSpec {
        scenes: &[("plus", |n| *n += 4)],
        ..AppSpec::new("Update", (200.0, 100.0), || 6u32, view)
    };
    let (_, state, _, _) = App::new(updated).into_parts(Some("plus"));
    assert_eq!(*state, 10);
}

#[test]
#[should_panic(expected = "AppSpec::without_init requires a state initializer")]
fn without_init_panics_with_guidance_when_launched_without_initializer() {
    let spec = AppSpec::<u32>::without_init("Missing", (100.0, 100.0), |_: &u32, _: &mut Cx<u32>| el());
    let _ = App::new(spec).into_parts(None);
}
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn init_send_overlaps_on_worker_thread_and_assembles_non_send_state_on_main_thread() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::mpsc;

    struct NonSendState {
        prewarmed_len: usize,
        worker_name: Option<String>,
        worker_tid: std::thread::ThreadId,
        finish_tid: std::thread::ThreadId,
        local_rc: Rc<RefCell<usize>>,
        bonus: usize,
    }

    let main_tid = std::thread::current().id();
    let local_rc = Rc::new(RefCell::new(7usize));
    let local_rc_finish = Rc::clone(&local_rc);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let spec = AppSpec::<NonSendState> {
        scenes: &[("boost", |s| s.bonus += 10)],
        ..AppSpec::without_init("InitSendOverlap", (200.0, 120.0), |_: &NonSendState, _: &mut Cx<NonSendState>| el())
    };
    let mut app = App::new(spec).init_send(
        move || {
            let cur = std::thread::current();
            started_tx.send(()).expect("signal worker started");
            release_rx.recv().expect("wait for main thread overlap check");
            (vec![1u8; 64], cur.name().map(str::to_owned), cur.id())
        },
        move |(buf, worker_name, worker_tid)| NonSendState {
            prewarmed_len: buf.len(),
            worker_name,
            worker_tid,
            finish_tid: std::thread::current().id(),
            local_rc: local_rc_finish,
            bonus: 5,
        },
    );

    assert!(!app.prewarm_init_is_running(), "init_send must start Cold before start_prewarm_init");
    app.start_prewarm_init();
    assert!(app.prewarm_init_is_running(), "start_prewarm_init must move state to Running");
    // Second call is idempotent.
    app.start_prewarm_init();
    assert!(app.prewarm_init_is_running());

    // Confirm the worker is actively executing in parallel with the main thread.
    started_rx.recv().expect("worker ran before try_into_parts");
    release_tx.send(()).expect("allow worker to finish");

    let (_, state, _, _) = app.try_into_parts(Some("boost")).expect("valid scene resolves");
    assert_eq!(state.prewarmed_len, 64);
    assert_eq!(state.worker_name.as_deref(), Some("rune-app-init"));
    assert_ne!(state.worker_tid, main_tid, "prewarm must execute on worker thread");
    assert_eq!(state.finish_tid, main_tid, "finish must execute on main thread");
    assert_eq!(*state.local_rc.borrow(), 7);
    assert_eq!(state.bonus, 15, "--scene must apply after finish");
}

#[test]
fn init_send_cold_stays_lazy_and_discards_before_join_on_invalid_scene() {
    use std::sync::atomic::AtomicBool;

    let prewarm_ran = Arc::new(AtomicBool::new(false));
    let finish_ran = Arc::new(AtomicBool::new(false));
    let p_flag = Arc::clone(&prewarm_ran);
    let f_flag = Arc::clone(&finish_ran);

    let spec = AppSpec::<u32>::without_init("ColdInvalid", (200.0, 120.0), |_: &u32, _: &mut Cx<u32>| el());
    let err = App::new(spec)
        .init_send(
            move || {
                p_flag.store(true, Ordering::SeqCst);
                42u32
            },
            move |v| {
                f_flag.store(true, Ordering::SeqCst);
                v
            },
        )
        .try_into_parts(Some("missing"));
    assert!(err.is_err());
    assert!(!prewarm_ran.load(Ordering::SeqCst), "Cold init_send must not run on invalid --scene");
    assert!(!finish_ran.load(Ordering::SeqCst), "finish must not run on invalid --scene");

    // Cold init_send with valid scene runs synchronously (headless / wasm32 path).
    let spec_ok = AppSpec::<u32> {
        scenes: &[("bump", |n| *n += 1)],
        ..AppSpec::without_init("ColdValid", (200.0, 120.0), |_: &u32, _: &mut Cx<u32>| el())
    };
    let (_, state, _, _) = App::new(spec_ok)
        .init_send(|| 41u32, |v| v)
        .try_into_parts(Some("bump"))
        .expect("cold init_send runs synchronously");
    assert_eq!(*state, 42);

    // Started (Running) init_send whose prewarm panics must be discarded cleanly on invalid --scene
    // without joining or unwinding, and without invoking finish.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let running_finish = Arc::new(AtomicBool::new(false));
        let rf = Arc::clone(&running_finish);
        let spec_run = AppSpec::<u32>::without_init("RunningInvalid", (200.0, 120.0), |_: &u32, _: &mut Cx<u32>| el());
        let mut app = App::new(spec_run).init_send(
            || -> u32 { panic!("prewarm panic must not be joined on invalid scene") },
            move |v| {
                rf.store(true, Ordering::SeqCst);
                v
            },
        );
        app.start_prewarm_init();
        assert!(app.prewarm_init_is_running());
        let err = app.try_into_parts(Some("missing"));
        assert!(err.is_err());
        assert!(!running_finish.load(Ordering::SeqCst));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn init_send_propagates_prewarm_panic_on_join() {
    use std::sync::atomic::AtomicBool;

    let finish_ran = Arc::new(AtomicBool::new(false));
    let f_flag = Arc::clone(&finish_ran);
    let spec = AppSpec::<u32>::without_init("PanicProp", (200.0, 120.0), |_: &u32, _: &mut Cx<u32>| el());
    let mut app = App::new(spec).init_send(
        || -> u32 { panic!("prewarm boom") },
        move |v| {
            f_flag.store(true, Ordering::SeqCst);
            v
        },
    );
    app.start_prewarm_init();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.try_into_parts(None)));
    let payload = match caught {
        Ok(_) => panic!("prewarm panic must propagate via resume_unwind"),
        Err(payload) => payload,
    };
    let msg = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("");
    assert!(msg.contains("prewarm boom"), "unexpected panic payload: {msg:?}");
    assert!(!finish_ran.load(Ordering::SeqCst), "finish must not run when prewarm panics");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn init_send_drop_reaps_running_worker_without_leaking_or_double_panicking() {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    let finished = Arc::new(AtomicBool::new(false));
    let f_worker = Arc::clone(&finished);
    let (started_tx, started_rx) = mpsc::channel();
    let spec = AppSpec::<u32>::without_init("DropReap", (200.0, 120.0), |_: &u32, _: &mut Cx<u32>| el());
    let mut app = App::new(spec).init_send(
        move || {
            started_tx.send(()).expect("signal started");
            std::thread::sleep(std::time::Duration::from_millis(15));
            f_worker.store(true, Ordering::SeqCst);
            7u32
        },
        |v| v,
    );
    app.start_prewarm_init();
    started_rx.recv().expect("worker started");
    drop(app);
    assert!(
        finished.load(Ordering::SeqCst),
        "dropping App with Running init_send must join and reap the worker before returning",
    );

    // Dropping a Running panicking worker during an unwind must not double-panic.
    let spec_p = AppSpec::<u32>::without_init("DropPanic", (200.0, 120.0), |_: &u32, _: &mut Cx<u32>| el());
    let mut panicking_app = App::new(spec_p).init_send(|| -> u32 { panic!("worker fail") }, |v| v);
    panicking_app.start_prewarm_init();
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = panicking_app;
        panic!("startup unwind");
    }));
    assert!(unwind.is_err(), "outer unwind must complete without aborting from double-panic");
}
