use super::*;
use crate::{Direction, Env, GrowthSpec, PointerButton, ScrollSpec, col, el, row};

#[test]
fn state_machine_room_rearms_only_when_stuck_with_velocity() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let views = (None, Some(NodeId(1)));

    // Room while idle is a no-op.
    let (took, effects) = step(&mut seq, &mut state, Event::Room { now: 1.0 });
    assert!(!took);
    assert!(effects.is_empty());
    assert_eq!(state, State::Idle);

    // Start active inside deadzone: Room does nothing because velocity is zero.
    let (took, _) = step(&mut seq, &mut state, Event::Down { views, origin: (100.0, 100.0), now: 1.0 });
    assert!(took);
    let (_, effects) = step(&mut seq, &mut state, Event::Room { now: 2.0 });
    assert!(effects.is_empty());
    assert!(matches!(state, State::Active { attempt: None, .. }));

    // Move pointer above origin: arms an attempt.
    let (_, effects) = step(&mut seq, &mut state, Event::Moved { at: (100.0, 20.0), now: 2.0 });
    assert_eq!(effects.into_iter().collect::<Vec<_>>(), vec![Effect::WakeAt(2.0)]);
    let State::Active { attempt: Some(first), .. } = state else { panic!("expected armed") };

    // Room while already armed does not disturb the pending attempt.
    let (_, effects) = step(&mut seq, &mut state, Event::Room { now: 2.5 });
    assert!(effects.is_empty());
    assert!(matches!(state, State::Active { attempt: Some(a), .. } if a == first));

    // Hitting the end marks it stuck (attempt: None).
    let (_, effects) = step(&mut seq, &mut state, Event::Stuck);
    assert!(effects.is_empty());
    assert!(matches!(state, State::Active { attempt: None, last, .. } if last == 2.0));

    // Room later at t = 7.0 re-arms with last = 7.0 so the first resumed frame has no dt jump.
    let (_, effects) = step(&mut seq, &mut state, Event::Room { now: 7.0 });
    assert_eq!(effects.into_iter().collect::<Vec<_>>(), vec![Effect::WakeAt(7.0)]);
    let State::Active { attempt: Some(resumed), last, .. } = state else { panic!("expected resumed") };
    assert_ne!(resumed, first);
    assert_eq!(last, 7.0);

    // Moving back inside deadzone clears attempt; Room does not re-arm inside deadzone.
    let (_, effects) = step(&mut seq, &mut state, Event::Moved { at: (100.0, 105.0), now: 7.5 });
    assert!(effects.is_empty());
    let (_, effects) = step(&mut seq, &mut state, Event::Room { now: 8.0 });
    assert!(effects.is_empty());
    assert!(matches!(state, State::Active { attempt: None, .. }));
}

fn scroll_y<S>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let i = rt.tree.find_slot(|n| n.named(key)).expect("scroll viewport");
    let st = rt.scroll.scrolls.get(&rt.tree.node(i).id).expect("scroll state");
    (st.offset, st.max)
}

fn scroll_x<S>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let i = rt.tree.find_slot(|n| n.named(key)).expect("scroll viewport");
    let st = rt.scroll.scrolls.get(&rt.tree.node(i).id).expect("scroll state");
    (st.x.offset, st.x.max)
}

#[test]
fn autoscroll_resumes_after_virtual_rows_prepend_at_top() {
    if !ENABLED { return; }
    struct Timeline {
        start: usize,
        end: usize,
    }
    fn view(s: &Timeline, _: &mut Cx<Timeline>) -> El {
        let start = s.start;
        let count = s.end - s.start;
        col()
            .key("scroll")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        count,
                        40.0,
                        move |_: &Timeline, i| format!("row-{}", start + i).into(),
                        move |_: &Timeline, i| el().key(format!("row-{}", start + i)).w_full().h(40.0),
                    ),
            )
    }

    let mut rt = Runtime::new(Timeline { start: 40, end: 80 }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (off0, max0) = scroll_y(&rt, "scroll");
    assert!(max0 > 1000.0 && (off0 - max0).abs() < 1.0, "starts pinned at bottom: off={off0} max={max0}");

    // Middle-click and release inside deadzone to latch autoscroll, then move pointer up.
    rt.button_down(100.0, 150.0, PointerButton::Middle);
    rt.button_up(100.0, 150.0, PointerButton::Middle);
    rt.pointer_move(100.0, 30.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().autoscroll_cursor().is_some(), "autoscroll latched");

    // Step until autoscroll hits the top (offset == 0) and stops waking.
    for _ in 0..300 {
        rt.frame(1.0 / 60.0);
        if scroll_y(&rt, "scroll").0 == 0.0 && rt.wake_deadline().is_none() {
            break;
        }
    }
    assert_eq!(scroll_y(&rt, "scroll").0, 0.0, "reached top of loaded history");
    assert_eq!(rt.wake_deadline(), None, "stuck at top arms no wake while waiting");
    assert!(rt.core().autoscroll_cursor().is_some(), "autoscroll stays active while waiting");

    // Staying at the top with no new content stays idle.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.wake_deadline(), None, "remains idle when nothing arrives");

    // Older messages arrive and prepend WITHOUT any pointer movement.
    rt.update(|s, _| s.start = 20);
    rt.frame(1.0 / 60.0);
    let (after_prepend, _) = scroll_y(&rt, "scroll");
    assert!(after_prepend > 400.0, "virtual list anchored offset down when older rows prepended: {after_prepend}");
    assert!(rt.wake_deadline().is_some(), "autoscroll must re-arm once room appears above");

    // Next frames resume scrolling up automatically without moving the pointer.
    let mut moved_up = false;
    for _ in 0..300 {
        rt.frame(1.0 / 60.0);
        let cur = scroll_y(&rt, "scroll").0;
        if cur < after_prepend - 1.0 { moved_up = true; }
        if cur == 0.0 && rt.wake_deadline().is_none() {
            break;
        }
    }
    assert!(moved_up, "autoscroll resumed scrolling upward without pointer movement");
    assert_eq!(scroll_y(&rt, "scroll").0, 0.0, "scrolled cleanly to the new top");
    assert_eq!(rt.wake_deadline(), None, "stops waking again at the new top");
}

#[test]
fn autoscroll_resumes_when_content_appends_at_bottom_and_stays_idle_in_deadzone() {
    if !ENABLED { return; }
    struct Feed {
        height: f32,
        mounted: bool,
    }
    fn view(s: &Feed, _: &mut Cx<Feed>) -> El {
        if !s.mounted { return el().key("empty").size(200.0, 200.0); }
        col()
            .key("feed")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("body").w_full().h(s.height))
    }

    let mut rt = Runtime::new(Feed { height: 600.0, mounted: true }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Latch autoscroll downward.
    rt.button_down(100.0, 50.0, PointerButton::Middle);
    rt.button_up(100.0, 50.0, PointerButton::Middle);
    rt.pointer_move(100.0, 170.0);
    rt.frame(1.0 / 60.0);

    for _ in 0..200 {
        rt.frame(1.0 / 60.0);
        let (off, max) = scroll_y(&rt, "feed");
        if (off - max).abs() < 1e-6 && rt.wake_deadline().is_none() {
            break;
        }
    }
    let (off, max) = scroll_y(&rt, "feed");
    assert!((off - max).abs() < 1e-6 && max == 400.0, "reached initial bottom: off={off} max={max}");
    assert_eq!(rt.wake_deadline(), None, "idle at bottom");

    // Append content without moving pointer -> resumes downward.
    rt.update(|s, _| s.height = 1200.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.wake_deadline().is_some(), "re-arms when bottom extends");
    for _ in 0..200 {
        rt.frame(1.0 / 60.0);
        let (off, max) = scroll_y(&rt, "feed");
        if (off - max).abs() < 1e-6 && rt.wake_deadline().is_none() {
            break;
        }
    }
    assert_eq!(scroll_y(&rt, "feed"), (1000.0, 1000.0), "scrolled to new bottom");
    assert_eq!(rt.wake_deadline(), None);

    // Move pointer back inside deadzone, then extend content: must NOT wake.
    rt.pointer_move(100.0, 55.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.height = 1600.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.wake_deadline(), None, "pointer in deadzone must not wake on content growth");
    assert_eq!(scroll_y(&rt, "feed").0, 1000.0);

    // Move pointer back out, reach end, then unmount viewport: autoscroll cancels cleanly.
    rt.pointer_move(100.0, 170.0);
    rt.frame(1.0 / 60.0);
    for _ in 0..200 {
        rt.frame(1.0 / 60.0);
        let (off, max) = scroll_y(&rt, "feed");
        if (off - max).abs() < 1e-6 && rt.wake_deadline().is_none() { break; }
    }
    rt.update(|s, _| s.mounted = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().autoscroll_cursor().is_none(), "unmounting viewport cancels stuck autoscroll");
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn autoscroll_horizontal_direction_matches_pointer_ltr_and_rtl() {
    if !ENABLED { return; }
    struct Strip {
        dir: Direction,
    }
    fn view(s: &Strip, _: &mut Cx<Strip>) -> El {
        row()
            .key("strip")
            .dir(s.dir)
            .size(200.0, 100.0)
            .scroll_x()
            .child(el().key("wide").w(800.0).h_full())
    }

    let pan_east = Some(crate::el::Cursor::Image(crate::cursor::pan((true, false), (1.0, 0.0))));
    let pan_west = Some(crate::el::Cursor::Image(crate::cursor::pan((true, false), (-1.0, 0.0))));

    // LTR: offset=0 is the left edge; moving pointer RIGHT increases offset (scrolls viewport right),
    // moving pointer LEFT decreases offset (scrolls viewport left).
    {
        let mut rt = Runtime::new(Strip { dir: Direction::Ltr }, view, (200.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(scroll_x(&rt, "strip"), (0.0, 600.0));

        rt.button_down(100.0, 50.0, PointerButton::Middle);
        rt.button_up(100.0, 50.0, PointerButton::Middle);

        // Pointer LEFT at offset 0 cannot scroll further left and stops waking.
        rt.pointer_move(20.0, 50.0);
        assert_eq!(rt.core().autoscroll_cursor(), pan_west, "LTR pointer left shows pan_west cursor");
        for _ in 0..5 { rt.frame(1.0 / 60.0); }
        assert_eq!(scroll_x(&rt, "strip").0, 0.0, "LTR pointer left at left edge stays at 0");
        assert_eq!(rt.wake_deadline(), None, "LTR stuck at left edge arms no wake");

        // Move pointer RIGHT: scrolls viewport right (increases x.offset).
        rt.pointer_move(180.0, 50.0);
        assert_eq!(rt.core().autoscroll_cursor(), pan_east, "LTR pointer right shows pan_east cursor");
        for _ in 0..15 { rt.frame(1.0 / 60.0); }
        let after_right = scroll_x(&rt, "strip").0;
        assert!(after_right > 10.0, "LTR pointer right must increase x.offset: {after_right}");

        // Move pointer LEFT: scrolls viewport left (decreases x.offset back toward 0).
        rt.pointer_move(20.0, 50.0);
        assert_eq!(rt.core().autoscroll_cursor(), pan_west);
        for _ in 0..10 { rt.frame(1.0 / 60.0); }
        let after_left = scroll_x(&rt, "strip").0;
        assert!(after_left < after_right - 1.0, "LTR pointer left must decrease x.offset: {after_right} -> {after_left}");
    }

    // RTL: offset=0 is the right edge; moving pointer LEFT increases offset (scrolls viewport left
    // toward further content), moving pointer RIGHT decreases offset (scrolls viewport right back toward 0).
    {
        let mut rt = Runtime::new(Strip { dir: Direction::Rtl }, view, (200.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(scroll_x(&rt, "strip"), (0.0, 600.0));

        rt.button_down(100.0, 50.0, PointerButton::Middle);
        rt.button_up(100.0, 50.0, PointerButton::Middle);

        // Pointer RIGHT at offset 0 (right edge) cannot scroll further right and stops waking.
        rt.pointer_move(180.0, 50.0);
        assert_eq!(rt.core().autoscroll_cursor(), pan_east, "RTL pointer right shows pan_east cursor");
        for _ in 0..5 { rt.frame(1.0 / 60.0); }
        assert_eq!(scroll_x(&rt, "strip").0, 0.0, "RTL pointer right at right edge stays at 0");
        assert_eq!(rt.wake_deadline(), None, "RTL stuck at right edge arms no wake");

        // Move pointer LEFT: scrolls viewport left (increases x.offset).
        rt.pointer_move(20.0, 50.0);
        assert_eq!(rt.core().autoscroll_cursor(), pan_west, "RTL pointer left shows pan_west cursor");
        for _ in 0..15 { rt.frame(1.0 / 60.0); }
        let after_left = scroll_x(&rt, "strip").0;
        assert!(after_left > 10.0, "RTL pointer left must increase x.offset: {after_left}");

        // Move pointer RIGHT: scrolls viewport right (decreases x.offset back toward 0).
        rt.pointer_move(180.0, 50.0);
        assert_eq!(rt.core().autoscroll_cursor(), pan_east);
        for _ in 0..10 { rt.frame(1.0 / 60.0); }
        let after_right = scroll_x(&rt, "strip").0;
        assert!(after_right < after_left - 1.0, "RTL pointer right must decrease x.offset: {after_left} -> {after_right}");
    }
}

#[test]
fn autoscroll_resumes_horizontal_ltr_and_rtl() {
    if !ENABLED { return; }
    struct Strip {
        width: f32,
        dir: Direction,
    }
    fn view(s: &Strip, _: &mut Cx<Strip>) -> El {
        row()
            .key("strip")
            .dir(s.dir)
            .size(200.0, 100.0)
            .scroll_x()
            .child(el().key("wide").w(s.width).h_full())
    }

    // Move pointer toward the scroll end (right in LTR, left in RTL) so x.offset increases toward max.
    for (dir, pointer_x) in [(Direction::Ltr, 180.0_f32), (Direction::Rtl, 20.0_f32)] {
        let mut rt = Runtime::new(Strip { width: 500.0, dir }, view, (200.0, 100.0), Env::new(true, 1.0));
        rt.frame(0.0);

        rt.button_down(100.0, 50.0, PointerButton::Middle);
        rt.button_up(100.0, 50.0, PointerButton::Middle);
        rt.pointer_move(pointer_x, 50.0);
        rt.frame(1.0 / 60.0);

        for _ in 0..200 {
            rt.frame(1.0 / 60.0);
            let (off, max) = scroll_x(&rt, "strip");
            if (off - max).abs() < 1e-6 && rt.wake_deadline().is_none() { break; }
        }
        assert_eq!(scroll_x(&rt, "strip"), (300.0, 300.0), "dir={dir:?}: reached initial x end");
        assert_eq!(rt.wake_deadline(), None, "dir={dir:?}: idle at x end");

        // Grow horizontal content without moving pointer -> autoscroll_has_room re-arms in that direction.
        rt.update(|s, _| s.width = 900.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.wake_deadline().is_some(), "dir={dir:?}: re-arms when x extent grows");
        for _ in 0..200 {
            rt.frame(1.0 / 60.0);
            let (off, max) = scroll_x(&rt, "strip");
            if (off - max).abs() < 1e-6 && rt.wake_deadline().is_none() { break; }
        }
        assert_eq!(scroll_x(&rt, "strip"), (700.0, 700.0), "dir={dir:?}: reached new x end");
        assert_eq!(rt.wake_deadline(), None, "dir={dir:?}: idle again at new x end");
    }
}

#[test]
fn runtime_autoscroll_override_enables_disables_and_cancels_across_platforms() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(1000.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().autoscroll_enabled(), ENABLED);

    // Explicitly disabled (e.g. macOS/iOS/Android web): middle press never starts autoscroll.
    rt.core_mut().set_autoscroll_enabled(false);
    assert!(!rt.core().autoscroll_enabled());
    rt.button_down(100.0, 50.0, PointerButton::Middle);
    assert!(!rt.core().autoscroll_active());
    assert!(rt.core().autoscroll_cursor().is_none());
    rt.button_up(100.0, 50.0, PointerButton::Middle);

    // Explicitly enabled (e.g. Windows/Linux/ChromeOS web): starts and scrolls on every target OS.
    rt.core_mut().set_autoscroll_enabled(true);
    assert!(rt.core().autoscroll_enabled());
    rt.button_down(100.0, 50.0, PointerButton::Middle);
    assert!(rt.core().autoscroll_active());
    assert!(rt.core().autoscroll_held());
    assert!(rt.core().autoscroll_cursor().is_some());
    rt.button_up(100.0, 50.0, PointerButton::Middle);
    assert!(rt.core().autoscroll_active(), "released inside deadzone stays latched");
    assert!(!rt.core().autoscroll_held());

    rt.pointer_move(100.0, 170.0);
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert!(scroll_y(&rt, "vp").0 > 10.0, "runtime-enabled autoscroll scrolls downward");

    // Disabling while active cancels immediately.
    rt.core_mut().set_autoscroll_enabled(false);
    assert!(!rt.core().autoscroll_active());
    assert!(rt.core().autoscroll_cursor().is_none());
}

#[test]
fn web_autoscroll_platform_classification() {
    use crate::platform::web_math::{web_autoscroll_enabled, web_autoscroll_enabled_from_hint};

    let cases = [
        // Chromium desktop with structured userAgentData.platform.
        ("Windows", "Win32", "Mozilla/5.0 (Windows NT 10.0; Win64; x64)", false, true),
        ("Linux", "Linux x86_64", "Mozilla/5.0 (X11; Linux x86_64)", false, true),
        ("Chrome OS", "Linux x86_64", "Mozilla/5.0 (X11; CrOS x86_64)", false, true),
        ("ChromeOS", "Linux x86_64", "", false, true),
        ("Chromium OS", "Linux x86_64", "", false, true),
        ("macOS", "MacIntel", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", false, false),
        ("macOS", "Win32", "", false, false),
        ("Android", "Linux armv8l", "Mozilla/5.0 (Linux; Android 15)", true, false),
        ("Android", "Linux armv8l", "Mozilla/5.0 (Linux; Android 15)", false, false),
        ("iOS", "iPhone", "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)", true, false),
        ("Linux", "Linux aarch64", "", true, false),
        // Authoritative userAgentData beats spoofed legacy platform/UA.
        ("Windows", "Linux armv8l", "Mozilla/5.0 (Linux; Android 14)", false, true),
        // Unknown userAgentData falls back to navigator.platform / userAgent.
        ("Unknown", "Linux x86_64", "Mozilla/5.0 (X11; Linux x86_64)", false, true),
        ("Unknown", "MacIntel", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", false, false),
        // Fallback when userAgentData is absent (Firefox, Safari, older browsers).
        ("", "Win32", "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:130.0)", false, true),
        ("", "Win64", "", false, true),
        ("", "Linux x86_64", "Mozilla/5.0 (X11; Linux x86_64; rv:130.0)", false, true),
        ("", "Linux aarch64", "Mozilla/5.0 (X11; Linux aarch64; rv:130.0)", false, true),
        ("", "CrOS x86_64", "", false, true),
        // Android Firefox reports navigator.platform = "Linux armv8l" without userAgentData.
        ("", "Linux armv8l", "Mozilla/5.0 (Android 14; Mobile; rv:130.0) Gecko/130.0 Firefox/130.0", false, false),
        ("", "Linux aarch64", "Mozilla/5.0 (Android 14; Tablet; rv:130.0)", false, false),
        // Safari macOS, iOS, and iPadOS desktop mode.
        ("", "MacIntel", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", false, false),
        ("", "iPhone", "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)", false, false),
        ("", "iPad", "Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X)", false, false),
        // Substring traps: "Darwin" contains "win"; Windows Phone / WinCE are mobile.
        ("Darwin", "Darwin", "", false, false),
        ("", "Darwin", "", false, false),
        ("Windows Phone", "Win32", "", false, false),
        ("", "WinCE", "", false, false),
        // Empty platform falls back to userAgent; unrecognized/missing stays disabled.
        ("", "", "Mozilla/5.0 (X11; Linux x86_64)", false, true),
        ("", "", "Mozilla/5.0 (Windows NT 10.0; Win64; x64)", false, true),
        ("", "", "Mozilla/5.0 (X11; CrOS x86_64)", false, true),
        ("", "", "Mozilla/5.0 (Linux; Android 15)", false, false),
        ("", "FreeBSD amd64", "", false, false),
        ("", "", "", false, false),
    ];
    for (uad, plat, ua, mobile, want) in cases {
        assert_eq!(
            web_autoscroll_enabled(uad, plat, ua, mobile),
            want,
            "uad={uad:?} plat={plat:?} ua={ua:?} mobile={mobile}"
        );
        let hint = format!("{uad}\x1f{plat}\x1f{ua}\x1f{}", if mobile { "1" } else { "0" });
        assert_eq!(web_autoscroll_enabled_from_hint(&hint), want, "hint={hint:?}");
    }
    assert!(!web_autoscroll_enabled_from_hint(""));
    assert!(!web_autoscroll_enabled_from_hint("\x1f\x1f\x1f0"));
}

#[test]
fn pointer_cancel_lost_capture_cancels_held_autoscroll_but_preserves_latched() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(1000.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_autoscroll_enabled(true);
    rt.frame(0.0);

    let mut control_click = false;
    // Abnormal lostpointercapture while middle button is still held cancels autoscroll.
    rt.button_down(100.0, 50.0, PointerButton::Middle);
    assert!(rt.core().autoscroll_held());
    assert!(crate::input::host_events::pointer_cancel(rt.core_mut(), &mut control_click, true));
    assert!(!rt.core().autoscroll_active());

    // Normal pointerup inside deadzone latches autoscroll; trailing lostpointercapture keeps it.
    rt.button_down(100.0, 50.0, PointerButton::Middle);
    rt.button_up(100.0, 50.0, PointerButton::Middle);
    assert!(rt.core().autoscroll_active() && !rt.core().autoscroll_held());
    assert!(!crate::input::host_events::pointer_cancel(rt.core_mut(), &mut control_click, true));
    assert!(rt.core().autoscroll_active(), "normal post-pointerup lostpointercapture preserves latch");

    // Full pointercancel (only_if_captured = false) still cancels latched autoscroll.
    assert!(crate::input::host_events::pointer_cancel(rt.core_mut(), &mut control_click, false));
    assert!(!rt.core().autoscroll_active());
}

#[test]
fn web_key_printable_cancels_active_autoscroll_while_text_field_focused() {
    struct Form {
        text: crate::TextEdit,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                crate::text_input(&s.text, crate::tok::type_::BODY)
                    .single_line()
                    .key("msg")
                    .w(160.0)
                    .h(30.0)
                    .on_edit(|s: &mut Form| &mut s.text),
            )
            .child(el().w_full().h(800.0))
    }

    let mut rt = Runtime::new(Form { text: crate::TextEdit::new("hello") }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_autoscroll_enabled(true);
    rt.frame(0.0);
    let path = rt.tree.iter_nodes().find(|n| n.named("msg")).unwrap().path.clone();
    rt.set_focus(Some(path.to_string()), true);
    rt.frame(0.0);

    // With autoscroll idle, printable keys in a focused field stay with the DOM text proxy.
    assert!(!rt.web_key(&rune_json::json!({ "kind": "key", "key": "a", "code": "KeyA" })));
    assert_eq!(rt.state.text.text, "hello");

    // Latch autoscroll over the scrollable area below the field.
    rt.button_down(100.0, 120.0, PointerButton::Middle);
    rt.button_up(100.0, 120.0, PointerButton::Middle);
    assert!(rt.core().autoscroll_active());

    // Pressing a printable key cancels autoscroll without modifying the focused field.
    rt.core_mut().take_key_consumed();
    rt.web_key(&rune_json::json!({ "kind": "key", "key": "a", "code": "KeyA" }));
    assert!(!rt.core().autoscroll_active(), "printable web_key cancels active autoscroll");
    assert!(rt.core_mut().take_key_consumed(), "cancelling key is marked consumed");
    rt.frame(0.0);
    assert_eq!(rt.state.text.text, "hello");
}

#[test]
fn autoscroll_guards_non_finite_coords_dt_speed_and_bounds() {
    assert_eq!(speed(f32::NAN), 0.0);
    assert_eq!(speed(f32::INFINITY), 0.0);
    assert_eq!(speed(f32::NEG_INFINITY), 0.0);
    assert_eq!(speed(1e20), MAX_SPEED);
    assert_eq!(speed(-1e20), -MAX_SPEED);

    let mut seq = Seq::default();
    let views = (None, Some(NodeId(1)));
    for (last, now) in [(1.0, f64::NAN), (1.0, f64::INFINITY), (f64::NAN, 2.0), (-f64::MAX, f64::MAX)] {
        let mut state = State::Idle;
        let _ = step(&mut seq, &mut state, Event::Down { views, origin: (50.0, 50.0), now: last });
        let _ = step(&mut seq, &mut state, Event::Moved { at: (50.0, 120.0), now: last });
        let State::Active { attempt: Some(attempt), .. } = state else { panic!("expected armed") };
        let (_, effects) = step(&mut seq, &mut state, Event::Due { attempt, now });
        let scroll = effects.into_iter().find_map(|e| match e { Effect::Scroll { by, .. } => Some(by), _ => None });
        assert_eq!(scroll, Some((0.0, 0.0)), "last={last}, now={now}");
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_xy()
            .child(el().size(800.0, 800.0).min_w(800.0).min_h(800.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.core_mut().set_autoscroll_enabled(true);
    rt.frame(0.0);
    let id = rt.tree.iter_nodes().find(|n| n.named("vp")).expect("vp").id;

    assert!(!rt.core_mut().autoscroll_down(f32::NAN, 50.0));
    assert!(!rt.core_mut().autoscroll_down(50.0, f32::INFINITY));
    assert!(rt.core_mut().autoscroll_down(50.0, 50.0));
    rt.core_mut().autoscroll_moved(f32::NAN, 50.0);
    rt.core_mut().autoscroll_moved(50.0, f32::NEG_INFINITY);
    assert!(!rt.core().pointer.autoscroll_armed());

    let st = rt.scroll.scrolls.get_mut(&id).expect("state");
    st.x.offset = 30.0;
    st.offset = 40.0;
    assert!(rt.core_mut().autoscroll_by((Some(id), Some(id)), (f64::NAN, 20.0)));
    assert_eq!((scroll_x(&rt, "vp").0, scroll_y(&rt, "vp").0), (30.0, 60.0));
    assert!(!rt.core_mut().autoscroll_by((Some(id), Some(id)), (f64::INFINITY, f64::NEG_INFINITY)));
    assert_eq!((scroll_x(&rt, "vp").0, scroll_y(&rt, "vp").0), (30.0, 60.0));

    let st = rt.scroll.scrolls.get_mut(&id).expect("state");
    st.x.offset = f64::NAN;
    st.offset = f64::INFINITY;
    assert!(rt.core_mut().autoscroll_by((Some(id), Some(id)), (10.0, 15.0)));
    assert_eq!((scroll_x(&rt, "vp").0, scroll_y(&rt, "vp").0), (10.0, 15.0));

    let st = rt.scroll.scrolls.get_mut(&id).expect("state");
    st.x.offset = f64::NAN;
    st.offset = f64::NAN;
    assert!(!rt.core_mut().autoscroll_by((Some(id), Some(id)), (f64::NAN, f64::NAN)));
    assert_eq!((scroll_x(&rt, "vp").0, scroll_y(&rt, "vp").0), (0.0, 0.0));

    for bad_max in [-5.0, f64::NAN, f64::INFINITY] {
        let st = rt.scroll.scrolls.get_mut(&id).expect("state");
        st.x.max = bad_max;
        st.max = bad_max;
        st.x.offset = 10.0;
        st.offset = 10.0;
        assert!(!rt.core().autoscroll_has_room((Some(id), Some(id)), (100.0, 100.0)));
        assert!(!rt.core().autoscroll_has_room((Some(id), Some(id)), (-100.0, -100.0)));
        let _ = rt.core_mut().autoscroll_by((Some(id), Some(id)), (10.0, 10.0));
        assert_eq!((scroll_x(&rt, "vp").0, scroll_y(&rt, "vp").0), (0.0, 0.0));
    }

    let st = rt.scroll.scrolls.get_mut(&id).expect("state");
    st.x.max = 200.0;
    st.max = 200.0;
    st.x.offset = f64::NAN;
    st.offset = f64::INFINITY;
    assert!(!rt.core().autoscroll_has_room((Some(id), Some(id)), (-100.0, -100.0)));
    assert!(rt.core().autoscroll_has_room((Some(id), Some(id)), (100.0, 100.0)));
}

#[test]
fn press_ending_autoscroll_notifies_on_any_press_without_activating_target() {
    #[derive(Default)]
    struct St {
        seen: Vec<(PointerButton, (f32, f32), bool, bool)>,
        target_hits: u32,
    }
    fn view(_: &St, _: &mut Cx<St>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .on_any_press(|s: &mut St, btn, p, _| {
                s.seen.push((btn, (p.window_x, p.window_y), p.pressing, p.touch()));
            })
            .child(el().key("blank").w_full().h(100.0))
            .child(
                el().key("target")
                    .w_full()
                    .h(500.0)
                    .on_press(|s: &mut St| s.target_hits += 1)
                    .on_secondary_press(|s: &mut St, _, _| s.target_hits += 1)
                    .on_middle_press(|s: &mut St| s.target_hits += 1)
                    .on_button(|s: &mut St, _, _| {
                        s.target_hits += 1;
                        true
                    }),
            )
    }
    let buttons = [
        PointerButton::Primary,
        PointerButton::Secondary,
        PointerButton::Middle,
        PointerButton::Back,
        PointerButton::Forward,
    ];
    for button in buttons {
        let mut rt = Runtime::new(St::default(), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.core_mut().set_autoscroll_enabled(true);
        rt.frame(0.0);
        // Latch autoscroll on the blank region above the interactive target.
        rt.button_down(100.0, 40.0, PointerButton::Middle);
        rt.button_up(100.0, 40.0, PointerButton::Middle);
        rt.frame(1.0 / 60.0);
        assert!(rt.core().autoscroll_active());
        rt.state.seen.clear();
        assert_eq!(rt.state.target_hits, 0);

        // Dismiss autoscroll over the target: observer hears it, target does not.
        rt.button_down(100.0, 140.0, button);
        rt.button_up(100.0, 140.0, button);
        rt.frame(1.0 / 60.0);
        assert!(!rt.core().autoscroll_active(), "{button:?} must end autoscroll");
        assert_eq!(rt.state.seen, [(button, (100.0, 140.0), true, false)], "{button:?}");
        assert_eq!(rt.state.target_hits, 0, "{button:?} must stay consumed");

        // The following press starts a clean gesture and reaches the target normally.
        rt.state.seen.clear();
        rt.button_down(100.0, 140.0, PointerButton::Primary);
        rt.button_up(100.0, 140.0, PointerButton::Primary);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.seen, [(PointerButton::Primary, (100.0, 140.0), true, false)]);
        assert_eq!(rt.state.target_hits, 1, "next press after {button:?} must reach target");
    }
}

#[test]
fn press_ending_autoscroll_preserves_press_activation_and_touch_has_none() {
    use crate::PressActivation;
    use crate::input::press_activation::{PlatformActivation, scope as activation_scope};

    #[derive(Default)]
    struct St {
        seen: Vec<(PointerButton, bool, bool, Option<PressActivation>)>,
        target_hits: u32,
    }
    fn view(_: &St, _: &mut Cx<St>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .on_any_press(|s: &mut St, btn, p, tx| {
                s.seen.push((btn, p.pressing, p.touch(), tx.press_activation()));
            })
            .child(el().key("body").w_full().h(600.0).on_press(|s: &mut St| s.target_hits += 1))
    }
    let setup = |autoscroll: bool| {
        let mut rt = Runtime::new(St::default(), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.core_mut().set_autoscroll_enabled(autoscroll);
        rt.window_focus(true);
        rt.frame(0.0);
        rt.button_down(100.0, 40.0, PointerButton::Middle);
        rt.button_up(100.0, 40.0, PointerButton::Middle);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().autoscroll_active(), autoscroll);
        rt.state.seen.clear();
        rt
    };
    for button in [
        PointerButton::Primary,
        PointerButton::Secondary,
        PointerButton::Middle,
        PointerButton::Back,
    ] {
        for (platform, expected) in [
            (PlatformActivation::Activating, PressActivation::Activating),
            (PlatformActivation::Ordinary, PressActivation::Ordinary),
        ] {
            for autoscroll in [false, true] {
                let mut rt = setup(autoscroll);
                {
                    let _guard = activation_scope(platform);
                    rt.button_down(100.0, 60.0, button);
                }
                rt.button_up(100.0, 60.0, button);
                rt.frame(1.0 / 60.0);
                assert_eq!(
                    rt.state.seen,
                    [(button, true, false, Some(expected))],
                    "{button:?}, autoscroll={autoscroll}",
                );
            }
        }
    }

    // A touch press ending autoscroll notifies observers with no mouse activation and no click.
    let mut rt = setup(true);
    rt.touch(1, crate::TouchPhase::Started, 100.0, 60.0, 0.1);
    rt.touch(1, crate::TouchPhase::Ended, 100.0, 60.0, 0.15);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().autoscroll_active());
    assert_eq!(rt.state.seen, [(PointerButton::Primary, true, true, None)]);
    assert_eq!(rt.state.target_hits, 0);
}

#[test]
fn chorded_press_ending_held_autoscroll_does_not_fire_on_any_press() {
    #[derive(Default)]
    struct St {
        seen: Vec<PointerButton>,
        target_hits: u32,
    }
    fn view(_: &St, _: &mut Cx<St>) -> El {
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .on_any_press(|s: &mut St, btn, _, _| s.seen.push(btn))
            .child(
                el().key("body")
                    .w_full()
                    .h(600.0)
                    .on_press(|s: &mut St| s.target_hits += 1)
                    .on_secondary_press(|s: &mut St, _, _| s.target_hits += 1),
            )
    }
    for button in [PointerButton::Primary, PointerButton::Secondary, PointerButton::Back] {
        let mut rt = Runtime::new(St::default(), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.core_mut().set_autoscroll_enabled(true);
        rt.frame(0.0);
        rt.button_down(100.0, 40.0, PointerButton::Middle);
        rt.frame(1.0 / 60.0);
        assert!(rt.core().autoscroll_held());
        rt.state.seen.clear();

        rt.button_down(100.0, 60.0, button);
        rt.button_up(100.0, 60.0, button);
        rt.button_up(100.0, 40.0, PointerButton::Middle);
        rt.frame(1.0 / 60.0);
        assert!(!rt.core().autoscroll_active(), "{button:?} must end held autoscroll");
        assert!(rt.state.seen.is_empty(), "chorded {button:?} must not fire on_any_press");
        assert_eq!(rt.state.target_hits, 0, "chorded {button:?} must stay consumed");
    }
}
