//! An `opacity_motion` with its own delay and start velocity keeps running across commits that
//! leave the opacity alone, instead of starting over (and waiting out its delay) at each one.
use rune::{Anim, App, AppSpec, Color, Curve, Cx, Easing, El, Env, Runtime, ScrollSpec, Spring, Velocity, col, el};

struct S {
    shown: bool,
    tick: u32,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let mut fade = Anim::new(Curve::Spring(Spring::new(0.3, 0.0)));
    fade.delay = 0.1;
    fade.velocity = Velocity::Uniform(-2.0);
    let e = el().key("e").size(50.0, 50.0).fill(Color::BLACK).opacity(if s.shown { 1.0 } else { 0.0 }).opacity_motion(fade);
    col().w_full().h_full().child(e).child(el().key(format!("tick{}", s.tick)).size(1.0, 1.0))
}

#[test]
fn an_unrelated_commit_doesnt_restart_a_fade() {
    let mut rt = Runtime::new(S { shown: true, tick: 0 }, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| s.shown = false);
    let opacity = |rt: &Runtime<S>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("e")).unwrap().opacity;
    let mut last = 1.0;
    for i in 0..40 {
        rt.update(|s, _| s.tick = i);
        rt.frame(1.0 / 60.0);
        let now = opacity(&rt);
        assert!(now <= last + 1e-4, "frame {i}: the fade went back from {last} to {now}");
        last = now;
    }
    assert!(last < 0.05, "it finished: {last}");
}

fn hidden(s: &S, _: &mut Cx<S>) -> El {
    let mut fade = Anim::new(Curve::Spring(Spring::new(0.3, 0.0)));
    fade.velocity = Velocity::Uniform(-2.0);
    let e = el().key("e").size(50.0, 50.0).fill(Color::BLACK).opacity(0.0).opacity_motion(fade);
    col().w_full().h_full().label(format!("tick {}", s.tick)).child(e)
}

#[test]
fn a_hidden_element_stays_still_across_commits() {
    let mut rt = Runtime::new(S { shown: false, tick: 0 }, hidden, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| s.tick = 1);
    for i in 0..3 {
        assert!(!rt.frame(1.0 / 60.0), "frame {i}: nothing to animate");
    }
}

struct ScrollFade {
    at_bottom: bool,
    watch_offset: bool,
}

fn scroll_fade_view(s: &ScrollFade, _: &mut Cx<ScrollFade>) -> El {
    let mut list = col()
        .key("scroll")
        .w_full()
        .h_full()
        .scroll(ScrollSpec { stick_bottom: true })
        .on_at_bottom(|s: &mut ScrollFade, at| s.at_bottom = at);
    if s.watch_offset {
        list = list.on_scroll_offset(|_| {});
    }
    for i in 0..40 {
        list = list.child(el().key(format!("r{i}")).w_full().h(40.0));
    }
    let badge = el()
        .key("badge")
        .absolute(0.0, 0.0)
        .size(40.0, 20.0)
        .fill(Color::BLACK)
        .opacity(if s.at_bottom { 0.0 } else { 1.0 })
        .opacity_motion(Curve::tween(0.25, Easing::LINEAR));
    col().w_full().h_full().child(list).child(badge)
}

fn badge_opacity(rt: &Runtime<ScrollFade>) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("badge"))
        .expect("badge element")
        .opacity
}

fn scroll_fade_runtime(headless_app: bool, at_bottom: bool, watch_offset: bool) -> Runtime<ScrollFade> {
    let size = (300.0, 200.0);
    let env = Env::new(true, 1.0);
    if headless_app {
        App::new(AppSpec::new(
            "ScrollFade",
            size,
            move || ScrollFade { at_bottom, watch_offset },
            scroll_fade_view,
        ))
        .headless_runtime(size, env)
    } else {
        Runtime::new(ScrollFade { at_bottom, watch_offset }, scroll_fade_view, size, env)
    }
}

#[test]
fn on_at_bottom_update_preserves_explicit_opacity_animation() {
    for (label, headless_app) in [("bare", false), ("headless_app", true)] {
        let mut rt = scroll_fade_runtime(headless_app, true, false);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.at_bottom, "{label}: starts at bottom");
        assert!(badge_opacity(&rt) < 1e-4, "{label}: starts hidden");

        // Scroll up away from the bottom and let the fade-in settle at opacity 1.0.
        rt.wheel(150.0, 100.0, 400.0);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        assert!(!rt.state.at_bottom, "{label}: scrolled up off bottom");
        assert!((badge_opacity(&rt) - 1.0).abs() < 1e-4, "{label}: badge visible off bottom");

        // Scroll back to the bottom so `on_at_bottom(true)` runs inside pre-build observer sync.
        rt.wheel(150.0, 100.0, -800.0);
        let mut anim0 = false;
        for _ in 0..60 {
            anim0 = rt.frame(1.0 / 60.0);
            if rt.state.at_bottom {
                break;
            }
        }
        assert!(rt.state.at_bottom, "{label}: reached bottom");
        let alpha0 = badge_opacity(&rt);
        assert!(anim0, "{label}: fade-out animation stays active on the observer frame");
        assert!(alpha0 > 0.0, "{label}: opacity did not snap to 0.0 on the observer frame: {alpha0}");

        // Mid-tween (~0.10 s into a 0.25 s linear tween): strictly between 0 and 1.
        let mut anim1 = false;
        for _ in 0..6 {
            anim1 = rt.frame(1.0 / 60.0);
        }
        let alpha1 = badge_opacity(&rt);
        assert!(anim1, "{label}: still animating mid-tween");
        assert!(
            alpha1 > 0.0 && alpha1 < 1.0 && alpha1 < alpha0,
            "{label}: mid-tween opacity progresses smoothly ({alpha0} -> {alpha1})"
        );

        // Settles cleanly to 0.0 past 0.25 s.
        for _ in 0..20 {
            rt.frame(1.0 / 60.0);
        }
        assert!(badge_opacity(&rt) < 1e-4, "{label}: fade-out settled to 0.0: {}", badge_opacity(&rt));
        assert!(!rt.frame(1.0 / 60.0), "{label}: idle after fade-out completes");
    }
}

#[test]
fn initial_mount_and_explicit_instant_or_settle_still_snap_at_bottom_opacity() {
    // Initial mount (`commits0 == 0`) snaps even when initial state starts mismatched (`at_bottom = false`).
    for (label, headless_app, watch_offset) in [
        ("bare_mount", false, true),
        ("headless_app_mount", true, false),
    ] {
        let mut rt = scroll_fade_runtime(headless_app, false, watch_offset);
        let anim = rt.frame(0.0);
        assert!(rt.state.at_bottom, "{label}: initial mount syncs at_bottom");
        assert!(badge_opacity(&rt) < 1e-4, "{label}: initial mount snaps opacity to 0.0: {}", badge_opacity(&rt));
        assert!(!anim, "{label}: initial mount starts no opacity tween");
    }

    // Explicit `tx.instant()` / `tx.settle()` paired with `tx.scroll_to_bottom` snaps on the same frame.
    for (label, headless_app, use_settle) in [
        ("bare_instant", false, false),
        ("bare_settle", false, true),
        ("headless_app_instant", true, false),
        ("headless_app_settle", true, true),
    ] {
        let mut rt = scroll_fade_runtime(headless_app, true, false);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.wheel(150.0, 100.0, 400.0);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        assert!(!rt.state.at_bottom, "{label}: scrolled up off bottom");
        assert!((badge_opacity(&rt) - 1.0).abs() < 1e-4, "{label}: badge visible before jump");

        rt.update(|_, tx| {
            if use_settle {
                tx.settle();
            } else {
                tx.instant();
            }
            tx.scroll_to_bottom("scroll");
        });
        let anim = rt.frame(1.0 / 60.0);
        assert!(rt.state.at_bottom, "{label}: observer dispatched on the same frame");
        assert!(badge_opacity(&rt) < 1e-4, "{label}: opacity snapped on the same frame: {}", badge_opacity(&rt));
        assert!(!anim, "{label}: no trailing opacity animation left running");
    }
}
