use rune::ScrollBars;

use super::press::{NUDGE_REST, page_step, steer_drag};
use super::tests::{frames, rect};
use super::*;

fn offset_y<S>(rt: &rune::Runtime<S>) -> f32 {
    -rect(rt, "content")[1]
}

fn offset_x<S>(rt: &rune::Runtime<S>) -> f32 {
    -rect(rt, "content")[0]
}

fn assert_near(actual: f32, expected: f32, eps: f32, label: &str) {
    assert!(
        (actual - expected).abs() <= eps,
        "{label}: expected {expected}, got {actual} (diff {})",
        (actual - expected).abs()
    );
}

#[test]
fn row_pitch_builder_defaults_off_sanitizes_invalid_values_and_stays_copy_partial_eq() {
    fn assert_copy_eq<T: Copy + PartialEq>(_: T) {}

    let k = Kit::neutral(true);
    for style in [
        ScrollBarStyle::from_kit(&k),
        ScrollBarStyle::scroll_view(&k),
        ScrollBarStyle::native(k.c.border_muted, k.c.border_strong),
        ScrollBarStyle::menu_scroll(k.c.border_muted, k.c.border_strong),
        ScrollBarStyle::windows(&k),
    ] {
        assert_eq!(style.track.row_pitch, 0.0, "steering is opt-in across all presets");
    }

    let base = ScrollBarStyle::from_kit(&k);
    let pitched = base.row_pitch(276.0);
    assert_copy_eq(pitched);
    assert_eq!(pitched.track.row_pitch, 276.0);
    assert_ne!(pitched, base);
    assert_eq!(pitched.row_pitch(0.0), base, "0.0 disables steering");
    assert_eq!(base.row_pitch(-10.0), base, "negative pitch disables steering");
    assert_eq!(base.row_pitch(f32::NAN), base, "NaN normalizes to 0.0 and preserves PartialEq");
    assert_eq!(base.row_pitch(f32::INFINITY), base, "+inf disables steering");
    assert_eq!(base.row_pitch(f32::NEG_INFINITY), base, "-inf disables steering");
}

#[test]
fn steer_drag_keeps_every_continuous_step_a_quarter_row_forward_across_aliasing_regimes() {
    // Regimes reported in #3118 (0.97, 1.46, 3.04 rows/px) plus exact integer aliasing (1.0, 2.0).
    let cases = [
        ("3-col grid 0.97 rows/px", 276.0_f32, 0.97_f32),
        ("2-col grid 1.46 rows/px", 276.0_f32, 1.46_f32),
        ("details list 3.04 rows/px", 24.0_f32, 3.04_f32),
        ("exact 1.00 row/px alias", 100.0_f32, 1.00_f32),
        ("exact 2.00 rows/px alias", 100.0_f32, 2.00_f32),
    ];

    for (name, pitch, rows_per_px) in cases {
        let per_px = pitch * rows_per_px;
        let pixels = 120usize;
        let max = per_px * pixels as f32;

        // Drag forward (0 -> max), 1 px per 16 ms frame.
        let mut shown = 0.0_f32;
        let mut last_to = 0.0_f32;
        for px in 1..=pixels {
            let to = if px == pixels { max } else { (per_px * px as f32).min(max) };
            let next = steer_drag(shown, to, last_to, 1.0 / 60.0, max, pitch);
            if px == pixels {
                assert_eq!(next, max, "{name}: must land exact at max");
            } else {
                let step = next - shown;
                assert!(step > 0.0, "{name} px {px}: forward drag moved backwards or stalled ({step})");
                if next < max {
                    let frac = (step / pitch).fract();
                    if (to - shown).abs() >= 0.5 * pitch {
                        assert_near(frac, 0.25, 1e-4, &format!("{name} px {px} forward quarter-row"));
                    } else {
                        assert_eq!(next, to, "{name} px {px} under half-pitch lands on to");
                        assert!(frac > 0.0 && frac < 0.5, "{name} px {px} linear sub-half step still reads forward ({frac})");
                    }
                    if rows_per_px >= 1.0 {
                        assert_near(frac, 0.25, 1e-4, &format!("{name} px {px} >=1 row/px always steers to 0.25"));
                    }
                }
                assert!(
                    (next - to).abs() <= 0.5 * pitch + 1e-3,
                    "{name} px {px}: drift {} exceeded half a row",
                    (next - to).abs()
                );
            }
            shown = next;
            last_to = to;
        }

        // Drag backward (max -> 0), 1 px per 16 ms frame.
        for px in (0..pixels).rev() {
            let to = if px == 0 { 0.0 } else { per_px * px as f32 };
            let next = steer_drag(shown, to, last_to, 1.0 / 60.0, max, pitch);
            if px == 0 {
                assert_eq!(next, 0.0, "{name}: must land exact at 0.0");
            } else {
                let step = shown - next;
                assert!(step > 0.0, "{name} rev px {px}: upward drag moved forward or stalled ({step})");
                if next > 0.0 {
                    let frac = (step / pitch).fract();
                    if (to - shown).abs() >= 0.5 * pitch {
                        assert_near(frac, 0.25, 1e-4, &format!("{name} rev px {px} upward quarter-row"));
                    } else {
                        assert_eq!(next, to, "{name} rev px {px} under half-pitch lands on to");
                        assert!(frac > 0.0 && frac < 0.5, "{name} rev px {px} linear sub-half step still reads upward ({frac})");
                    }
                    if rows_per_px >= 1.0 {
                        assert_near(frac, 0.25, 1e-4, &format!("{name} rev px {px} >=1 row/px always steers to 0.25"));
                    }
                }
                assert!(
                    (next - to).abs() <= 0.5 * pitch + 1e-3,
                    "{name} rev px {px}: drift {} exceeded half a row",
                    (next - to).abs()
                );
            }
            shown = next;
            last_to = to;
        }
    }
}

#[test]
fn steer_drag_nudge_preserves_raw_delta_and_exact_endpoints() {
    let pitch = 276.0_f32;
    let max = 100_000.0_f32;
    let per_px = 1.46 * pitch; // 402.96 pt/px

    // Two continuous steps leave shown behind to by -115.92 pt; a 3rd continuous step would jump
    // +2.25 rows (621 pt) to catch up.
    let s1 = steer_drag(0.0, per_px, 0.0, 0.016, max, pitch);
    assert_near(s1, 1.25 * pitch, 1e-3, "step 1");
    let s2 = steer_drag(s1, 2.0 * per_px, per_px, 0.016, max, pitch);
    assert_near(s2, 2.5 * pitch, 1e-3, "step 2");

    let catchup = steer_drag(s2, 3.0 * per_px, 2.0 * per_px, 0.05, max, pitch);
    assert_near(catchup - s2, 2.25 * pitch, 1e-3, "continuous step (<100ms) catches up by 2.25 rows");

    let nudge = steer_drag(s2, 3.0 * per_px, 2.0 * per_px, NUDGE_REST, max, pitch);
    assert_near(nudge - s2, per_px, 1e-3, "nudge (>=100ms) moves exact raw 1 px delta");
    assert_near(nudge - 3.0 * per_px, s2 - 2.0 * per_px, 1e-3, "nudge preserves offset from to");

    // Endpoints stay exact even when nudging after a rest with a positive/negative offset.
    assert_eq!(steer_drag(s1 + 100.0, 0.0, per_px, 0.25, max, pitch), 0.0, "nudge to 0.0 lands exact");
    assert_eq!(steer_drag(max - per_px - 100.0, max, max - per_px, 0.25, max, pitch), max, "nudge to max lands exact");
}

#[test]
fn page_step_snaps_above_one_row_and_falls_back_below() {
    assert_eq!(page_step(600.0, 0.0), None, "disabled");
    assert_eq!(page_step(200.0, 276.0), None, "0.9 * 200 = 180 < 276 falls back to linear");
    assert_eq!(page_step(300.0, 276.0), None, "0.9 * 300 = 270 < 276 falls back to linear");
    // 0.9 * 320 = 288 >= 276 -> round(288/276 - 0.25) + 0.25 = round(0.793) + 0.25 = 1.25 * 276
    assert_near(page_step(320.0, 276.0).unwrap(), 1.25 * 276.0, 1e-3, "just over 1 row");
    // 0.9 * 600 = 540 >= 276 -> round(540/276 - 0.25) + 0.25 = round(1.706) + 0.25 = 2.25 * 276
    assert_near(page_step(600.0, 276.0).unwrap(), 2.25 * 276.0, 1e-3, "600 pt viewport");
}

#[derive(Clone, Copy)]
struct ListSpec {
    viewport_h: f32,
    content_h: f32,
    pitch: f32,
    top_offset: f32,
    thumb_only: bool,
}

fn vertical_list_view(spec: &ListSpec, _: &mut rune::Cx<ListSpec>) -> El {
    let k = Kit::neutral(true);
    let base = if spec.thumb_only {
        ScrollBarStyle::scroll_view(&k)
    } else {
        ScrollBarStyle::from_kit(&k)
    };
    let style = base.always_visible().track_offset(spec.top_offset, 0.0).row_pitch(spec.pitch);
    col().size(200.0, spec.viewport_h).child(
        col()
            .key("scroll")
            .w_full()
            .h(spec.viewport_h)
            .scroll(rune::ScrollSpec { stick_bottom: false })
            .child(el().key("content").w_full().h(spec.content_h))
            .scroll_bar_styled(style),
    )
}

#[test]
fn runtime_continuous_thumb_drag_steers_both_ways_and_hits_exact_endpoints() {
    // Viewport 400 pt -> track len = 400 - 4 = 396 pt, min_thumb = 24 pt -> travel = 372 pt.
    // Choose max so 1 px of thumb travel = 1.46 * 276 = 402.96 pt (exact 2-col grid from #3118).
    let pitch = 276.0_f32;
    let per_px = 1.46 * pitch;
    let travel = 372.0_f32;
    let max = per_px * travel;
    let spec = ListSpec { viewport_h: 400.0, content_h: 400.0 + max, pitch, top_offset: 0.0, thumb_only: false };

    let mut rt = rune::Runtime::new(spec, vertical_list_view, (200.0, 400.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 2);

    let thumb = rect(&rt, "thumb");
    let x = thumb[0] + thumb[2] * 0.5;
    let y0 = thumb[1] + thumb[3] * 0.5;
    rt.pointer_move(x, y0);
    rt.pointer_down(x, y0);
    rt.frame(1.0 / 60.0);

    // Drag down 15 single-pixel steps at 60 Hz.
    let mut prev = offset_y(&rt);
    assert_eq!(prev, 0.0);
    for px in 1..=15 {
        rt.pointer_move(x, y0 + px as f32);
        rt.frame(1.0 / 60.0);
        let cur = offset_y(&rt);
        let step = cur - prev;
        assert!(step > 0.0, "down px {px}: must advance forward (got {step})");
        assert_near((step / pitch).fract(), 0.25, 1e-3, &format!("down px {px} quarter-row phase"));
        assert!(
            (cur - per_px * px as f32).abs() <= 0.5 * pitch + 0.5,
            "down px {px}: stayed within half a row of linear target"
        );
        prev = cur;
    }

    // Drag all the way past the bottom of the track: must land exact at max.
    rt.pointer_move(x, y0 + travel + 20.0);
    rt.frame(1.0 / 60.0);
    assert_near(offset_y(&rt), max, 1e-2, "bottom endpoint is exact");

    // Drag back up 10 single-pixel steps from the bottom (starting from y0 + travel).
    prev = offset_y(&rt);
    for step_i in 1..=10 {
        let target_px = travel - step_i as f32;
        rt.pointer_move(x, y0 + target_px);
        rt.frame(1.0 / 60.0);
        let cur = offset_y(&rt);
        let delta = prev - cur;
        assert!(delta > 0.0, "up step {step_i}: must move upward (got {delta})");
        assert_near((delta / pitch).fract(), 0.25, 1e-3, &format!("up step {step_i} quarter-row phase"));
        prev = cur;
    }

    // Drag all the way to the top: must land exact at 0.0.
    rt.pointer_move(x, y0 - 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(offset_y(&rt), 0.0, "top endpoint is exact");
    rt.pointer_up(x, y0 - 20.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());
}

#[test]
fn runtime_nudge_after_100ms_rest_preserves_raw_delta_and_ignores_sideways_jitter() {
    let pitch = 276.0_f32;
    let per_px = 1.46 * pitch;
    let travel = 372.0_f32;
    let max = per_px * travel;
    let spec = ListSpec { viewport_h: 400.0, content_h: 400.0 + max, pitch, top_offset: 0.0, thumb_only: false };

    let mut rt = rune::Runtime::new(spec, vertical_list_view, (200.0, 400.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 2);

    let thumb = rect(&rt, "thumb");
    let x = thumb[0] + thumb[2] * 0.5;
    let y0 = thumb[1] + thumb[3] * 0.5;
    rt.pointer_move(x, y0);
    rt.pointer_down(x, y0);
    rt.frame(1.0 / 60.0);

    // 2 continuous 1 px moves -> shown = 2.5 * pitch = 690.0, raw to = 2 * 402.96 = 805.92.
    rt.pointer_move(x, y0 + 1.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x, y0 + 2.0);
    rt.frame(1.0 / 60.0);
    let before_rest = offset_y(&rt);
    assert_near(before_rest, 2.5 * pitch, 1e-2, "2 continuous steps land on 2.5 rows");

    // Midway through the rest (60 ms), twitch 1 px sideways (dy = 0): must NOT snap shown and must
    // NOT reset the 100 ms rest timer.
    rt.frame(0.06);
    rt.pointer_move(x + 1.0, y0 + 2.0);
    rt.frame(0.06);
    assert_near(offset_y(&rt), before_rest, 1e-3, "sideways jitter does not snap offset");

    // Now total time since last scroll-axis move is 120 ms (>= 100 ms): a 1 px nudge moves by
    // exact raw per_px (1.46 rows), NOT the 2.25-row catch-up step!
    rt.pointer_move(x + 1.0, y0 + 3.0);
    rt.frame(1.0 / 60.0);
    let after_nudge = offset_y(&rt);
    assert_near(after_nudge - before_rest, per_px, 0.2, "1 px nudge after >=100 ms moves exact raw delta");

    // A second nudge after another 120 ms rest also moves exact raw per_px.
    rt.frame(0.12);
    rt.pointer_move(x + 1.0, y0 + 4.0);
    rt.frame(1.0 / 60.0);
    let after_second_nudge = offset_y(&rt);
    assert_near(after_second_nudge - after_nudge, per_px, 0.2, "second nudge also moves exact raw delta");

    // Resuming continuous dragging (< 100 ms) steers again to a quarter row.
    rt.pointer_move(x + 1.0, y0 + 5.0);
    rt.frame(1.0 / 60.0);
    let resumed = offset_y(&rt);
    assert_near(((resumed - after_second_nudge) / pitch).fract(), 0.25, 1e-3, "resumed drag steers again");

    // Resting >= 100 ms and nudging straight to top lands exact at 0.0.
    rt.frame(0.15);
    rt.pointer_move(x + 1.0, y0 - 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(offset_y(&rt), 0.0, "nudge to top lands exact at 0.0");

    rt.pointer_up(x + 1.0, y0 - 10.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());
}

#[test]
fn runtime_thumb_only_scroll_view_also_steers_drags() {
    // ScrollView preset: inset 8 pt, min_thumb 32 pt -> track len = 400 - 16 = 384, travel = 352.
    let pitch = 276.0_f32;
    let per_px = 0.97 * pitch; // 3-col grid aliasing regime
    let travel = 352.0_f32;
    let max = per_px * travel;
    let spec = ListSpec { viewport_h: 400.0, content_h: 400.0 + max, pitch, top_offset: 0.0, thumb_only: true };

    let mut rt = rune::Runtime::new(spec, vertical_list_view, (200.0, 400.0), rune::Env::new(true, 1.0));
    frames(&mut rt, 2);

    let thumb = rect(&rt, "thumb");
    let x = thumb[0] + thumb[2] * 0.5;
    let y0 = thumb[1] + thumb[3] * 0.5;
    rt.pointer_move(x, y0);
    rt.pointer_down(x, y0);
    rt.frame(1.0 / 60.0);

    let mut prev = 0.0;
    for px in 1..=8 {
        rt.pointer_move(x, y0 + px as f32);
        rt.frame(1.0 / 60.0);
        let cur = offset_y(&rt);
        let step = cur - prev;
        assert!(step > 0.0, "thumb_only px {px}: forward move");
        assert_near((step / pitch).fract(), 0.25, 1e-3, &format!("thumb_only px {px} quarter-row"));
        prev = cur;
    }
    rt.pointer_up(x, y0 + 8.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn runtime_track_page_steps_snap_when_viewport_fits_row_and_fall_back_when_smaller() {
    let pitch = 276.0_f32;

    // 1. Viewport 600 pt -> 0.9 * 600 = 540 >= 276 -> snapped page step = 2.25 * 276 = 621.0.
    let big = ListSpec { viewport_h: 600.0, content_h: 10_000.0, pitch, top_offset: 0.0, thumb_only: false };
    let mut rt = rune::Runtime::new(big, vertical_list_view, (200.0, 600.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.set_system_scroller_jumps(false);
    frames(&mut rt, 2);

    let bar = rect(&rt, "scroll-bar");
    let bx = bar[0] + bar[2] * 0.5;
    let bottom_y = bar[1] + bar[3] - 6.0;
    let top_y = bar[1] + 6.0;

    // Click below thumb: page down by 2.25 * 276 = 621.0.
    rt.pointer_move(bx, bottom_y);
    rt.pointer_down(bx, bottom_y);
    rt.frame(1.0 / 60.0);
    assert_near(offset_y(&rt), 621.0, 1e-2, "first page down snaps to 2.25 * pitch");

    // Hold past PAGE_DELAY (300 ms) to trigger repeat page: another +621.0 -> 1242.0.
    rt.frame(0.35);
    assert_near(offset_y(&rt), 1242.0, 1e-2, "held repeat page down snaps to +2.25 * pitch");
    rt.pointer_up(bx, bottom_y);
    rt.frame(1.0 / 60.0);

    // Click above thumb: page up by -621.0 -> 621.0.
    rt.pointer_move(bx, top_y);
    rt.pointer_down(bx, top_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, top_y);
    rt.frame(1.0 / 60.0);
    assert_near(offset_y(&rt), 621.0, 1e-2, "page up snaps to -2.25 * pitch");

    // 2. Viewport 200 pt -> 0.9 * 200 = 180 < 276 -> linear fallback of 180.0.
    let small = ListSpec { viewport_h: 200.0, content_h: 10_000.0, pitch, top_offset: 0.0, thumb_only: false };
    let mut rt = rune::Runtime::new(small, vertical_list_view, (200.0, 200.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.set_system_scroller_jumps(false);
    frames(&mut rt, 2);

    let bar = rect(&rt, "scroll-bar");
    let bx = bar[0] + bar[2] * 0.5;
    let bottom_y = bar[1] + bar[3] - 6.0;
    rt.pointer_move(bx, bottom_y);
    rt.pointer_down(bx, bottom_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, bottom_y);
    rt.frame(1.0 / 60.0);
    assert_near(offset_y(&rt), 180.0, 1e-2, "when 0.9 * visible < pitch, page falls back to 0.9 * visible");
}

#[test]
fn runtime_short_list_stays_linear_with_row_pitch_enabled() {
    // Viewport 400 pt -> track 396 pt. Content 2000 pt -> max = 1600 pt.
    // thumb len = 396 * 400 / 2000 = 79.2 pt -> travel = 316.8 pt -> ~5.05 pt/px << 0.5 * 276 (138 pt).
    let pitch = 276.0_f32;
    let spec = ListSpec { viewport_h: 400.0, content_h: 2000.0, pitch, top_offset: 0.0, thumb_only: false };
    let mut rt = rune::Runtime::new(spec, vertical_list_view, (200.0, 400.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 2);

    let thumb = rect(&rt, "thumb");
    let travel = 396.0 - thumb[3];
    let per_px = 1600.0 / travel;
    assert!(per_px < 0.5 * pitch, "short list must be under half a row per pixel");

    let x = thumb[0] + thumb[2] * 0.5;
    let y0 = thumb[1] + thumb[3] * 0.5;
    rt.pointer_move(x, y0);
    rt.pointer_down(x, y0);
    rt.frame(1.0 / 60.0);

    for px in 1..=12 {
        rt.pointer_move(x, y0 + px as f32);
        rt.frame(1.0 / 60.0);
        assert_near(offset_y(&rt), per_px * px as f32, 1e-2, &format!("short list px {px} stays linear"));
    }
    rt.pointer_up(x, y0 + 12.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn runtime_horizontal_scroll_bar_supports_row_pitch_for_drags_and_pages() {
    fn horiz_view(_: &(), _: &mut rune::Cx<()>) -> El {
        let k = Kit::neutral(true);
        let style = ScrollBarStyle::from_kit(&k).horizontal().always_visible().row_pitch(100.0);
        col().size(400.0, 120.0).child(
            rune::row()
                .key("hscroll")
                .w_full()
                .h(120.0)
                .scroll_x()
                .child(el().key("content").w(400.0 + 372.0 * 146.0).h(120.0))
                .scroll_bar_styled(style),
        )
    }

    let mut rt = rune::Runtime::new((), horiz_view, (400.0, 120.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.set_system_scroller_jumps(false);
    frames(&mut rt, 2);

    // Page right: 0.9 * 400 = 360 >= 100 -> round(3.6 - 0.25) + 0.25 = 3.25 * 100 = 325.0.
    let bar = rect(&rt, "scroll-bar");
    let by = bar[1] + bar[3] * 0.5;
    let right_x = bar[0] + bar[2] - 6.0;
    rt.pointer_move(right_x, by);
    rt.pointer_down(right_x, by);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(right_x, by);
    rt.frame(1.0 / 60.0);
    assert_near(offset_x(&rt), 325.0, 1e-2, "horizontal track page snaps to 3.25 * pitch");

    // Drag thumb right 3 single-pixel steps: each moves by (k + 0.25) * 100.
    let thumb = rect(&rt, "thumb");
    let x0 = thumb[0] + thumb[2] * 0.5;
    let y0 = thumb[1] + thumb[3] * 0.5;
    rt.pointer_move(x0, y0);
    rt.pointer_down(x0, y0);
    rt.frame(1.0 / 60.0);
    let mut prev = offset_x(&rt);
    for px in 1..=3 {
        rt.pointer_move(x0 + px as f32, y0);
        rt.frame(1.0 / 60.0);
        let cur = offset_x(&rt);
        let step = cur - prev;
        assert!(step > 0.0, "horizontal drag px {px} moves right");
        assert_near((step / 100.0).fract(), 0.25, 1e-3, &format!("horizontal drag px {px} quarter-row"));
        prev = cur;
    }
    rt.pointer_up(x0 + 3.0, y0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn runtime_track_page_excludes_track_offset_top_in_steered_and_linear_paths() {
    // Details list from #3202: 200 pt viewport, 24 pt sticky header -> 176 pt of rows in view.
    // 1. With row_pitch(22.0): 0.9 * 176 = 158.4 -> 7.25 * 22 = 159.5 pt (< 176 pt, zero skipped).
    let steered = ListSpec {
        viewport_h: 200.0,
        content_h: 2_000.0,
        pitch: 22.0,
        top_offset: 24.0,
        thumb_only: false,
    };
    let mut rt = rune::Runtime::new(steered, vertical_list_view, (200.0, 200.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.set_system_scroller_jumps(false);
    frames(&mut rt, 2);

    let bar = rect(&rt, "scroll-bar");
    let bx = bar[0] + bar[2] * 0.5;
    let bottom_y = bar[1] + bar[3] - 6.0;
    let top_y = bar[1] + 6.0;

    rt.pointer_move(bx, bottom_y);
    rt.pointer_down(bx, bottom_y);
    rt.frame(1.0 / 60.0);
    assert_near(offset_y(&rt), 159.5, 1e-2, "steered page down uses viewport - top (7.25 * 22)");

    // Held repeat also pages by 159.5 -> 319.0.
    rt.frame(0.35);
    assert_near(offset_y(&rt), 319.0, 1e-2, "held repeat steered page down uses viewport - top");
    rt.pointer_up(bx, bottom_y);
    rt.frame(1.0 / 60.0);

    // Page up subtracts 159.5 -> 159.5.
    rt.pointer_move(bx, top_y);
    rt.pointer_down(bx, top_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, top_y);
    rt.frame(1.0 / 60.0);
    assert_near(offset_y(&rt), 159.5, 1e-2, "steered page up uses viewport - top");
    assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());

    // 2. Without row_pitch (linear vertical fallback): 0.9 * (200 - 24) = 158.4 pt (< 176 pt).
    let linear = ListSpec {
        viewport_h: 200.0,
        content_h: 2_000.0,
        pitch: 0.0,
        top_offset: 24.0,
        thumb_only: false,
    };
    let mut rt = rune::Runtime::new(linear, vertical_list_view, (200.0, 200.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.set_system_scroller_jumps(false);
    frames(&mut rt, 2);

    let bar = rect(&rt, "scroll-bar");
    let bx = bar[0] + bar[2] * 0.5;
    let bottom_y = bar[1] + bar[3] - 6.0;
    let top_y = bar[1] + 6.0;

    rt.pointer_move(bx, bottom_y);
    rt.pointer_down(bx, bottom_y);
    rt.frame(1.0 / 60.0);
    assert_near(offset_y(&rt), 158.4, 1e-2, "linear vertical page down uses 0.9 * (viewport - top)");

    rt.frame(0.35);
    assert_near(offset_y(&rt), 316.8, 1e-2, "held repeat linear page down uses 0.9 * (viewport - top)");
    rt.pointer_up(bx, bottom_y);
    rt.frame(1.0 / 60.0);

    rt.pointer_move(bx, top_y);
    rt.pointer_down(bx, top_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, top_y);
    rt.frame(1.0 / 60.0);
    assert_near(offset_y(&rt), 158.4, 1e-2, "linear vertical page up uses 0.9 * (viewport - top)");
    assert!(rt.live_only_warnings().is_empty(), "{:#?}", rt.live_only_warnings());

    // 3. row_pitch(165.0): 0.9 * 200 = 180 >= 165, but 0.9 * (200 - 24) = 158.4 < 165, so it must
    // fall back to linear 158.4 pt rather than snapping to 1.25 * 165 = 206.25 pt.
    let threshold = ListSpec {
        viewport_h: 200.0,
        content_h: 10_000.0,
        pitch: 165.0,
        top_offset: 24.0,
        thumb_only: false,
    };
    let mut rt = rune::Runtime::new(threshold, vertical_list_view, (200.0, 200.0), rune::Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.set_system_scroller_jumps(false);
    frames(&mut rt, 2);

    let bar = rect(&rt, "scroll-bar");
    let bx = bar[0] + bar[2] * 0.5;
    let bottom_y = bar[1] + bar[3] - 6.0;
    rt.pointer_move(bx, bottom_y);
    rt.pointer_down(bx, bottom_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(bx, bottom_y);
    rt.frame(1.0 / 60.0);
    assert_near(offset_y(&rt), 158.4, 1e-2, "pitch threshold compares against 0.9 * (viewport - top)");
}

#[test]
fn runtime_horizontal_track_page_excludes_track_offset_top_in_steered_and_linear_paths() {
    fn horiz_view(pitch: &f32, _: &mut rune::Cx<f32>) -> El {
        let k = Kit::neutral(true);
        let style = ScrollBarStyle::from_kit(&k)
            .horizontal()
            .always_visible()
            .track_offset(24.0, 0.0)
            .row_pitch(*pitch);
        col().size(200.0, 120.0).child(
            rune::row()
                .key("hscroll")
                .w_full()
                .h(120.0)
                .scroll_x()
                .child(el().key("content").w(10_000.0).h(120.0))
                .scroll_bar_styled(style),
        )
    }

    for (pitch, expected, label) in [
        (0.0_f32, 158.4_f32, "horizontal linear page uses 0.9 * (viewport - top)"),
        (22.0_f32, 159.5_f32, "horizontal steered page uses viewport - top"),
    ] {
        let mut rt = rune::Runtime::new(pitch, horiz_view, (200.0, 120.0), rune::Env::new(true, 1.0));
        rt.set_system_scroll_bars(ScrollBars::Always);
        rt.set_system_scroller_jumps(false);
        frames(&mut rt, 2);

        let bar = rect(&rt, "scroll-bar");
        let by = bar[1] + bar[3] * 0.5;
        let right_x = bar[0] + bar[2] - 6.0;
        rt.pointer_move(right_x, by);
        rt.pointer_down(right_x, by);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(right_x, by);
        rt.frame(1.0 / 60.0);
        assert_near(offset_x(&rt), expected, 1e-2, label);
    }
}
