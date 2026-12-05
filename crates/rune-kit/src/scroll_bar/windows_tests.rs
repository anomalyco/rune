use std::sync::atomic::{AtomicUsize, Ordering};

use rune::ScrollBars;

use super::tests::{frames, info, opacity, rect, top};
use super::*;

fn win_view(rows: &usize, _: &mut rune::Cx<usize>) -> El {
    let k = Kit::neutral(true);
    col().size(200.0, 100.0).child(
        col()
            .key("scroll")
            .w_full()
            .h(100.0)
            .scroll(rune::ScrollSpec { stick_bottom: false })
            .child(col().children((0..*rows).map(|i| el().key(format!("row{i}")).w_full().h(20.0))))
            .scroll_bar_styled(ScrollBarStyle::windows(&k)),
    )
}

fn find_under<S>(rt: &rune::Runtime<S>, track_key: &str, child_key: &str) -> rune::ElementInfo {
    let suffix = format!("/{track_key}/{child_key}");
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(&suffix))
        .unwrap_or_else(|| panic!("missing {suffix}"))
}

#[test]
fn windows_preset_matches_measured_metrics_and_leaves_from_kit_unchanged() {
    let k = Kit::neutral(true);
    // Default `from_kit` metrics must not move.
    let kit_style = ScrollBarStyle::from_kit(&k);
    assert_eq!(kit_style.strip(), TRACK);
    assert_eq!((kit_style.width, kit_style.hover_width, kit_style.track.min_thumb, kit_style.track.arrow), (THUMB, THUMB_HOVER, MIN_THUMB, 0.0));
    assert_eq!(kit_style.thumb_radius(), THUMB_HOVER / 2.0);

    // Windows 11 measured metrics: 17 px strip, 17 px arrows, 6 px centred thumb, >=17 px long, 2 px radius.
    let mut rt = rune::Runtime::new(20usize, win_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    // Always shown even when the system preference is WhenScrolling.
    assert_eq!(rt.system_scroll_bars(), ScrollBars::WhenScrolling);
    frames(&mut rt, 2);

    let bar = info(&rt, "scroll-bar");
    let up = info(&rt, "arrow-start");
    let down = info(&rt, "arrow-end");
    let thumb = info(&rt, "thumb");

    assert_eq!(bar.rect, [183.0, 0.0, WINDOWS_STRIP, 100.0], "17 pt strip flush along right edge");
    assert_eq!(bar.opacity, 1.0, "always shown while overflowing");
    assert_eq!(bar.fill, k.c.layer_02, "trough fill from kit");

    assert_eq!(up.rect, [183.0, 0.0, WINDOWS_STRIP, WINDOWS_ARROW], "17×17 start arrow at top");
    assert_eq!(down.rect, [183.0, 83.0, WINDOWS_STRIP, WINDOWS_ARROW], "17×17 end arrow at bottom");
    assert_eq!(up.text_color, Some(k.c.icon_muted));
    assert_eq!(down.text_color, Some(k.c.icon_muted));

    // Thumb track is 100 - 34 = 66 pt; viewport is 100 of 400 -> 66 * 0.25 = 16.5, clamped to min 17 pt.
    assert_eq!(thumb.rect, [188.5, 17.0, WINDOWS_THUMB, WINDOWS_MIN_THUMB], "6 pt thumb centred in 17 pt strip, min 17 pt");
    assert_eq!(thumb.radius, WINDOWS_RADIUS, "2 pt corner radius");
    assert_eq!(thumb.fill, k.c.icon_muted);

    // At the end of the list, thumb lands flush above the bottom arrow.
    rt.wheel(100.0, 50.0, -10_000.0);
    frames(&mut rt, 20);
    let end_thumb = rect(&rt, "thumb");
    assert_eq!(end_thumb[1] + end_thumb[3], 83.0, "thumb ends flush with bottom arrow");

    // When content fits, strip, arrows and thumb collapse to zero extent.
    rt.update(|rows, _| *rows = 3);
    frames(&mut rt, 2);
    assert_eq!(rect(&rt, "scroll-bar")[3], 0.0);
    assert_eq!(rect(&rt, "arrow-start")[3], 0.0);
    assert_eq!(rect(&rt, "arrow-end")[3], 0.0);
    assert_eq!(rect(&rt, "thumb")[3], 0.0);
}

#[test]
fn windows_arrow_buttons_step_repeat_highlight_and_scroll_with_zero_commits() {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    fn counted(rows: &usize, cx: &mut rune::Cx<usize>) -> El {
        RUNS.fetch_add(1, Ordering::Relaxed);
        win_view(rows, cx)
    }
    let k = Kit::neutral(true);
    RUNS.store(0, Ordering::Relaxed);
    // 40 rows (800 pt tall in a 100 pt viewport -> max 700 pt) gives plenty of room for both
    // down and up hold-repeat sequences without hitting either clamp.
    let mut rt = rune::Runtime::new(40usize, counted, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.check_live_only(false);
    frames(&mut rt, 2);
    let (runs, generation) = (RUNS.load(Ordering::Relaxed), rune::commit_generation());

    // Hovering bottom arrow highlights it without highlighting top arrow or thumb.
    rt.pointer_move(191.0, 91.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "arrow-end").fill, k.c.hover);
    assert_eq!(info(&rt, "arrow-end").text_color, Some(k.c.icon_base));
    assert_eq!(info(&rt, "arrow-start").fill, Color::TRANSPARENT);
    assert_eq!(info(&rt, "thumb").fill, k.c.icon_muted, "hovering arrow leaves thumb at rest");

    // Holding bottom arrow shows pressed fill while held, steps once immediately, then repeats
    // after PAGE_DELAY (300 ms) every PAGE_EVERY (60 ms): a 30-frame (500 ms) hold runs 1 initial
    // step + 3 repeats = 4 steps (-160 pt).
    rt.pointer_down(191.0, 91.0);
    frames(&mut rt, 30);
    assert_eq!(info(&rt, "arrow-end").fill, k.c.pressed, "held arrow shows pressed fill");
    assert_eq!(info(&rt, "thumb").fill, k.c.icon_muted, "pressing arrow leaves thumb at rest");
    rt.pointer_up(191.0, 91.0);
    frames(&mut rt, 10);
    let after_hold = top(&rt);
    assert_eq!(after_hold, -4.0 * ARROW_STEP, "30-frame hold runs initial step + 3 repeats");

    // Single short click on bottom arrow steps down by exactly ARROW_STEP (40 pt).
    rt.pointer_down(191.0, 91.0);
    frames(&mut rt, 1);
    assert_eq!(top(&rt), -5.0 * ARROW_STEP);
    rt.pointer_up(191.0, 91.0);
    frames(&mut rt, 10);
    let after_single = top(&rt);
    assert_eq!(after_single, -5.0 * ARROW_STEP, "releasing stops stepping");

    // Holding top arrow from -200 pt (5 up-steps of room) waits PAGE_DELAY then repeats up,
    // and dragging off pauses repeat well before reaching 0.
    rt.pointer_move(191.0, 8.0);
    rt.pointer_down(191.0, 8.0);
    frames(&mut rt, 10);
    assert_eq!(top(&rt), -4.0 * ARROW_STEP, "one up-step immediately, waits before repeating");
    frames(&mut rt, 20);
    let paused_at = top(&rt);
    assert_eq!(paused_at, -ARROW_STEP, "30-frame top-arrow hold runs initial step + 3 repeats");
    rt.pointer_move(100.0, 50.0);
    frames(&mut rt, 30);
    assert_eq!(top(&rt), paused_at, "dragging off top arrow pauses repeat");
    rt.pointer_up(100.0, 50.0);
    frames(&mut rt, 2);

    // Step down once so we can verify top arrow steps back up by exactly ARROW_STEP.
    rt.pointer_move(191.0, 91.0);
    rt.pointer_down(191.0, 91.0);
    frames(&mut rt, 1);
    rt.pointer_up(191.0, 91.0);
    frames(&mut rt, 2);
    assert_eq!(top(&rt), -2.0 * ARROW_STEP);
    rt.pointer_move(191.0, 8.0);
    rt.pointer_down(191.0, 8.0);
    frames(&mut rt, 1);
    rt.pointer_up(191.0, 8.0);
    frames(&mut rt, 2);
    assert_eq!(top(&rt), -ARROW_STEP);

    // Wheel over an arrow button still scrolls the viewport.
    rt.wheel(191.0, 8.0, -20.0);
    frames(&mut rt, 2);
    assert_eq!(top(&rt), -ARROW_STEP - 20.0);

    assert_eq!((RUNS.load(Ordering::Relaxed), rune::commit_generation()), (runs, generation), "zero view commits");
    assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());
}

#[test]
fn windows_track_pages_on_plain_or_alt_click_and_jumps_on_shift_click() {
    let run = |y: f32, mods: rune::Mods, hold: usize| {
        let mut rt = rune::Runtime::new(20usize, win_view, (200.0, 100.0), rune::Env::new(true, 1.0));
        rt.check_live_only(false);
        frames(&mut rt, 2);
        rt.physical_input(rune::PhysicalInput::Modifiers(mods));
        rt.pointer_move(191.0, y);
        rt.pointer_down(191.0, y);
        frames(&mut rt, hold);
        rt.pointer_up(191.0, y);
        rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::default()));
        frames(&mut rt, 10);
        assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());
        top(&rt)
    };

    // y = 74 is between thumb bottom (34) and bottom arrow top (83).
    assert_eq!(run(74.0, rune::Mods::default(), 1), -90.0, "plain track click pages down once");
    assert_eq!(run(74.0, rune::Mods::default(), 60), -270.0, "held track click stops once thumb reaches pointer");
    assert_eq!(run(81.0, rune::Mods::default(), 60), -300.0, "held near track end pages all the way to max");
    assert_eq!(
        run(74.0, rune::Mods { alt: true, ..Default::default() }, 1),
        -90.0,
        "Alt/Option+click does not jump on Windows preset"
    );

    // Shift+click centres the thumb at y = 74 (track local 57 -> thumb top 57 - 8.5 = 48.5;
    // travel = 66 - 17 = 49 -> offset = 48.5 / 49 * 300 ≈ 296.94).
    let jumped = run(74.0, rune::Mods { shift: true, ..Default::default() }, 1);
    let expected = -(48.5 / 49.0 * 300.0);
    assert!((jumped - expected).abs() < 0.25, "Shift+click centres thumb at click: got {jumped}, expected {expected}");
}

#[test]
fn windows_horizontal_rtl_and_xy_corner_work_with_arrows() {
    // 1. Horizontal LTR: left/right arrows, track paging, Shift+click jump.
    fn h_view(rtl: &bool, _: &mut rune::Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let dir = if *rtl { rune::Direction::Rtl } else { rune::Direction::Ltr };
        col().size(200.0, 100.0).dir(dir).child(
            rune::row()
                .key("hscroll")
                .w_full()
                .h(100.0)
                .scroll_x()
                .child(el().key("wide").w(600.0).h(100.0))
                .scroll_bar_styled(ScrollBarStyle::windows(&k).horizontal()),
        )
    }

    let mut rt = rune::Runtime::new(false, h_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut rt, 2);
    assert_eq!(rect(&rt, "scroll-bar"), [0.0, 83.0, 200.0, 17.0]);
    assert_eq!(rect(&rt, "arrow-start"), [0.0, 83.0, 17.0, 17.0], "left arrow at x=0");
    assert_eq!(rect(&rt, "arrow-end"), [183.0, 83.0, 17.0, 17.0], "right arrow at x=183");
    let ht = info(&rt, "thumb");
    assert_eq!((ht.rect[0], ht.rect[1], ht.rect[3], ht.radius), (17.0, 88.5, 6.0, 2.0));

    // Clicking right arrow steps horizontally by 40 pt.
    rt.pointer_move(191.0, 91.0);
    rt.pointer_down(191.0, 91.0);
    frames(&mut rt, 1);
    rt.pointer_up(191.0, 91.0);
    frames(&mut rt, 2);
    assert_eq!(rect(&rt, "wide")[0], -ARROW_STEP);

    // Plain horizontal track click pages by 90% of viewport width (180 pt).
    rt.pointer_move(160.0, 91.0);
    rt.pointer_down(160.0, 91.0);
    frames(&mut rt, 1);
    rt.pointer_up(160.0, 91.0);
    frames(&mut rt, 2);
    assert_eq!(rect(&rt, "wide")[0], -(ARROW_STEP + 180.0));

    // Shift+click near the right end jumps straight there.
    rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods { shift: true, ..Default::default() }));
    rt.pointer_move(175.0, 91.0);
    rt.pointer_down(175.0, 91.0);
    frames(&mut rt, 1);
    rt.pointer_up(175.0, 91.0);
    rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::default()));
    frames(&mut rt, 2);
    assert_eq!(rect(&rt, "wide")[0], -400.0, "Shift+click jumps to horizontal max");

    // 2. Horizontal RTL: start arrow on right, end arrow on left, thumb starts at right.
    let mut rtl = rune::Runtime::new(true, h_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut rtl, 2);
    assert_eq!(rect(&rtl, "arrow-start"), [183.0, 83.0, 17.0, 17.0], "RTL start arrow on right");
    assert_eq!(rect(&rtl, "arrow-end"), [0.0, 83.0, 17.0, 17.0], "RTL end arrow on left");
    let rt_thumb = rect(&rtl, "thumb");
    assert!((rt_thumb[0] + rt_thumb[2] - 183.0).abs() < 0.01, "RTL thumb starts flush with right arrow: {rt_thumb:?}");
    let x0 = rect(&rtl, "wide")[0];
    // Clicking left (end) arrow scrolls toward horizontal max; thumb moves left.
    rtl.pointer_move(8.0, 91.0);
    rtl.pointer_down(8.0, 91.0);
    frames(&mut rtl, 1);
    rtl.pointer_up(8.0, 91.0);
    frames(&mut rtl, 2);
    assert!(rect(&rtl, "thumb")[0] < rt_thumb[0], "RTL end arrow moves thumb left");
    assert_ne!(rect(&rtl, "wide")[0], x0);
    // Clicking right (start) arrow returns to start.
    rtl.pointer_move(191.0, 91.0);
    rtl.pointer_down(191.0, 91.0);
    frames(&mut rtl, 1);
    rtl.pointer_up(191.0, 91.0);
    frames(&mut rtl, 2);
    assert_eq!(rect(&rtl, "wide")[0], x0, "RTL start arrow returns to start");

    // 3. Two-axis scroll_xy: 17×17 corner stays clear, arrows do not overlap.
    fn xy_win(_: &(), _: &mut rune::Cx<()>) -> El {
        let k = Kit::neutral(true);
        let w = ScrollBarStyle::windows(&k);
        col().size(200.0, 120.0).child(
            col()
                .key("scroll")
                .w_full()
                .h(120.0)
                .scroll_xy()
                .child(el().key("canvas").size(800.0, 600.0))
                .scroll_bars_xy_styled(w, w.horizontal()),
        )
    }
    let mut xy = rune::Runtime::new((), xy_win, (200.0, 120.0), rune::Env::new(true, 1.0));
    frames(&mut xy, 2);
    assert_eq!(rect(&xy, "scroll-bar"), [183.0, 0.0, 17.0, 103.0]);
    assert_eq!(rect(&xy, "scroll-bar-x"), [0.0, 103.0, 183.0, 17.0]);
    let v_end = find_under(&xy, "scroll-bar", "arrow-end").rect;
    let h_end = find_under(&xy, "scroll-bar-x", "arrow-end").rect;
    assert_eq!(v_end, [183.0, 86.0, 17.0, 17.0], "vertical end arrow stops above corner");
    assert_eq!(h_end, [166.0, 103.0, 17.0, 17.0], "horizontal end arrow stops left of corner");
    assert_eq!(opacity(&xy, "scroll-bar"), 1.0);
    assert_eq!(opacity(&xy, "scroll-bar-x"), 1.0);
}

#[test]
fn windows_preset_supports_symmetric_hover_widening_and_vertical_rtl() {
    fn view(rtl: &bool, _: &mut rune::Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let dir = if *rtl { rune::Direction::Rtl } else { rune::Direction::Ltr };
        col().size(200.0, 100.0).dir(dir).child(
            col()
                .key("scroll")
                .w_full()
                .h(100.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(col().children((0..20).map(|i| el().key(format!("row{i}")).w_full().h(20.0))))
                .scroll_bar_styled(ScrollBarStyle::windows(&k).hover_width(8.0)),
        )
    }

    let mut rt = rune::Runtime::new(false, view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut rt, 2);
    assert_eq!(rect(&rt, "scroll-bar")[2], 17.0, "hover_width 8 stays inside 17 pt strip");
    assert_eq!((rect(&rt, "thumb")[0], rect(&rt, "thumb")[2]), (188.5, 6.0), "centred at rest");
    rt.pointer_move(191.0, 22.0);
    frames(&mut rt, 30);
    assert_eq!((rect(&rt, "thumb")[0], rect(&rt, "thumb")[2]), (187.5, 8.0), "widens symmetrically from centre");

    let mut rtl = rune::Runtime::new(true, view, (200.0, 100.0), rune::Env::new(true, 1.0));
    frames(&mut rtl, 2);
    assert_eq!(rect(&rtl, "scroll-bar"), [0.0, 0.0, 17.0, 100.0]);
    assert_eq!(rect(&rtl, "arrow-start"), [0.0, 0.0, 17.0, 17.0]);
    assert_eq!(rect(&rtl, "arrow-end"), [0.0, 83.0, 17.0, 17.0]);
    assert_eq!((rect(&rtl, "thumb")[0], rect(&rtl, "thumb")[2]), (5.5, 6.0));
}

#[test]
fn windows_track_shift_click_jumps_when_shift_released_in_same_batch() {
    let mut rt = rune::Runtime::new(20usize, win_view, (200.0, 100.0), rune::Env::new(true, 1.0));
    rt.check_live_only(false);
    frames(&mut rt, 2);

    rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods { shift: true, ..Default::default() }));
    rt.pointer_move(191.0, 74.0);
    rt.pointer_down(191.0, 74.0);
    rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::default()));
    frames(&mut rt, 1);
    rt.pointer_up(191.0, 74.0);
    frames(&mut rt, 10);

    let expected = -(48.5 / 49.0 * 300.0);
    assert!(
        (top(&rt) - expected).abs() < 0.25,
        "Shift+click with same-batch Shift release should jump to {expected}, got {}",
        top(&rt),
    );
}
