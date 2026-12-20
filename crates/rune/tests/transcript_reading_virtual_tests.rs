//! Regression tests for #7252 Cases F and D:
//! - Case F: nested `virtual_rows` inside a rebased outer virtual list past
//!   `VIRTUAL_REBASE_THRESHOLD` (`131,072 pt`) and past `2^24 pt` (`20,000,000 pt`), including
//!   instant jumps, notched wheel scrolling, return-to-bottom / re-enter history, hit-testing,
//!   and a 3,400-row transcript with concurrent tail growth across fractional scales and 60/120 Hz.
//! - Case D: wheel-notch scroll direction and exact `120 pt` travel across unmeasured outer row
//!   growth (`D-1`) and short nested virtual list (`extent <= viewport`, `tail = 480 pt`) shrink
//!   (`D-2`), with exact-estimate and omitted-refresh controls across `Chromium`/`FastStart`,
//!   `60/120 Hz`, and `[1.0, 1.8, 1.98]`.

use std::borrow::Cow;

use rune::{
    Color, Cx, El, Env, FontSmoothing, GrowthSpec, Runtime, ScrollSpec, VirtualFill, WheelCurve,
    WheelEvent, col, el, text,
};

const BAND_COLOR_A: Color = Color { r: 0.16, g: 0.22, b: 0.30, a: 1.0 };
const BAND_COLOR_B: Color = Color { r: 0.20, g: 0.28, b: 0.36, a: 1.0 };
const MARKER_COLOR: Color = Color { r: 0.90, g: 0.25, b: 0.25, a: 1.0 };
const TAIL_COLOR: Color = Color { r: 0.12, g: 0.55, b: 0.72, a: 1.0 };

fn device_pixel_f64(offset: f64, scale: f64) -> f64 {
    (offset * scale).round() / scale
}

fn settle<S: 'static>(rt: &mut Runtime<S>, dt: f64, max_frames: usize) {
    rt.frame(0.0);
    for _ in 0..max_frames {
        if !rt.frame(dt) {
            break;
        }
    }
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing live element keyed {key:?}"))
        .rect
}

// ============================================================================
// Case F — Nested virtual window past VIRTUAL_REBASE_THRESHOLD (131,072 pt)
// ============================================================================

const CASE_F_BANDS: usize = 128;
const CASE_F_BAND_H: f32 = 32.0;
const CASE_F_VP_H: f32 = 480.0;

#[derive(Clone, Copy)]
struct CaseFState {
    lead_count: usize,
    lead_h: f32,
    last_lead_h: f32,
    tail_h: f32,
    instant_outer: bool,
}

impl CaseFState {
    fn lead_total(&self) -> f64 {
        (self.lead_count - 1) as f64 * f64::from(self.lead_h) + f64::from(self.last_lead_h)
    }
}

fn case_f_view(s: &CaseFState, _: &mut Cx<CaseFState>) -> El {
    let total_rows = s.lead_count + 2;
    let mid_idx = s.lead_count;
    let tail_idx = s.lead_count + 1;
    let lead_h = s.lead_h;
    let last_lead_h = s.last_lead_h;
    let tail_h = s.tail_h;

    let mut outer = col()
        .key("outer")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_overscan(0.0, 0.0)
        .virtual_fill(VirtualFill::Eager)
        .virtual_rows_version(1u32)
        .virtual_row_heights_version((s.lead_count, s.lead_h.to_bits(), s.last_lead_h.to_bits(), s.tail_h.to_bits()))
        .virtual_row_heights(move |st: &CaseFState, i| {
            if i + 1 < st.lead_count {
                Some(st.lead_h)
            } else if i + 1 == st.lead_count {
                Some(st.last_lead_h)
            } else if i == st.lead_count {
                Some(CASE_F_BANDS as f32 * CASE_F_BAND_H)
            } else {
                Some(st.tail_h)
            }
        })
        .virtual_rows(
            total_rows,
            lead_h,
            move |_: &CaseFState, i| {
                if i == mid_idx {
                    Cow::Borrowed("mid")
                } else if i == tail_idx {
                    Cow::Borrowed("tail")
                } else {
                    Cow::Owned(format!("lead-{i}"))
                }
            },
            move |_: &CaseFState, i| {
                if i == mid_idx {
                    col().key("mid").w_full().child(
                        col()
                            .key("inner")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .instant_changes()
                            .virtual_overscan(0.0, 0.0)
                            .virtual_fill(VirtualFill::Eager)
                            .virtual_rows_version(1u32)
                            .virtual_rows(
                                CASE_F_BANDS,
                                CASE_F_BAND_H,
                                |_: &CaseFState, b| Cow::Owned(format!("band-{b}")),
                                |_: &CaseFState, b| {
                                    let bg = if b % 2 == 0 { BAND_COLOR_A } else { BAND_COLOR_B };
                                    el()
                                        .w_full()
                                        .h(CASE_F_BAND_H)
                                        .fill(bg)
                                        .child(text(format!("Band {b}")).color(Color::WHITE))
                                },
                            ),
                    )
                } else if i == tail_idx {
                    el().key("tail").w_full().h(tail_h).fill(TAIL_COLOR)
                } else {
                    let h = if i + 1 == mid_idx { last_lead_h } else { lead_h };
                    el().w_full().h(h)
                }
            },
        );
    if s.instant_outer {
        outer = outer.instant_changes();
    }
    col()
        .key("vp")
        .size(400.0, CASE_F_VP_H)
        .scroll(ScrollSpec::stick_bottom())
        .child(outer)
}

fn make_case_f_runtime(state: CaseFState, scale: f32) -> Runtime<CaseFState> {
    let mut rt = Runtime::new(state, case_f_view, (400.0, CASE_F_VP_H), Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.set_paint_keep_strict(true);
    rt.set_wheel_glide(true);
    rt.set_wheel_curve(WheelCurve::Chromium);
    settle(&mut rt, 1.0 / 60.0, 24);
    rt.pointer_move(200.0, 240.0);
    rt
}

fn assert_all_16_visible_bands<S: 'static>(
    rt: &Runtime<S>,
    expected_first: usize,
    tag: &str,
) {
    let elems = rt.elements();
    let mut visible_keys: Vec<usize> = Vec::new();
    for b in expected_first..expected_first + 16 {
        let key = format!("band-{b}");
        let info = elems
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key.as_str()))
            .unwrap_or_else(|| panic!("{tag}: missing visible nested band {key:?}"));
        let top = info.rect[1];
        let bot = info.rect[1] + info.rect[3];
        assert!(
            bot > 0.0 && top < CASE_F_VP_H,
            "{tag}: {key} rect {:?} lies outside viewport [0, {CASE_F_VP_H}]",
            info.rect
        );
        visible_keys.push(b);
    }
    assert_eq!(visible_keys.len(), 16, "{tag}: expected all 16 visible bands");
}

fn assert_element_at_hits_visible_bands<S: 'static>(
    rt: &Runtime<S>,
    expected_first: usize,
    tag: &str,
) {
    for sample_idx in [1usize, 5, 10, 14] {
        let key = format!("band-{}", expected_first + sample_idx);
        let rect = rect_of(rt, &key);
        let mid_y = (rect[1] + rect[3] * 0.5).clamp(1.0, CASE_F_VP_H - 1.0);
        let hit = rt
            .element_at(200.0, mid_y)
            .unwrap_or_else(|| panic!("{tag}: element_at(200, {mid_y}) missed {key}"));
        assert!(
            hit.key() == Some(key.as_str()) || hit.path().contains(&format!("/{key}/")),
            "{tag}: element_at(200, {mid_y}) hit {:?} ({}) instead of {key}",
            hit.key(),
            hit.path()
        );
    }
}

#[test]
fn case_f_nested_window_threshold_control_and_past_rebase_threshold() {
    let dt = 1.0 / 60.0;
    for (label, lead_count, lead_h, last_lead_h) in [
        ("control-131072", 1_024usize, 128.0f32, 128.0f32),
        ("rebased-131073", 1_024usize, 128.0f32, 129.0f32),
        ("rebased-20M", 20_000usize, 1_000.0f32, 1_000.0f32),
    ] {
        let state = CaseFState {
            lead_count,
            lead_h,
            last_lead_h,
            tail_h: 480.0,
            instant_outer: true,
        };
        let lead_total = state.lead_total();
        let mut rt = make_case_f_runtime(state, 1.0);
        assert_eq!(rt.scroll_pinned("vp"), Some(true), "{label}: must start bottom-pinned");
        rt.update(|_, tx| tx.scroll_to_bottom_instant("vp"));
        settle(&mut rt, dt, 24);
        assert_eq!(rt.scroll_pinned("vp"), Some(true), "{label}: must stay bottom-pinned");
        assert_eq!(
            rt.scroll_max_f64("vp"),
            Some((0.0, lead_total + CASE_F_BANDS as f64 * f64::from(CASE_F_BAND_H))),
            "{label}: logical scroll max mismatch"
        );

        // 1. Instant jump into nested list at non-32-aligned offset (+16 pt -> 16 visible bands 0..16).
        let target_jump = lead_total + 16.0;
        rt.update(move |_, tx| tx.scroll_to_instant_f64("vp", 0.0, target_jump));
        settle(&mut rt, dt, 16);
        assert_eq!(rt.scroll_pinned("vp"), Some(false), "{label}: must detach on jump");
        for f in 0..60 {
            rt.frame(dt);
            assert_all_16_visible_bands(&rt, 0, &format!("{label}/jump f={f}"));
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label}/jump PaintKeep f={f}");
        }
        assert_element_at_hits_visible_bands(&rt, 0, &format!("{label}/jump"));

        // 2. Notched wheel scroll inside nested list (+120 pt upward from lead + 136 -> lead + 16).
        let wheel_start = lead_total + 136.0;
        rt.update(move |_, tx| tx.scroll_to_instant_f64("vp", 0.0, wheel_start));
        settle(&mut rt, dt, 16);
        rt.wheel_event(WheelEvent::new(0.0, 120.0).at(200.0, 240.0).notch(true));
        for f in 0..40 {
            rt.frame(dt);
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label}/wheel ease f={f}");
            if !rt.animating && f > 6 {
                break;
            }
        }
        let landed = rt.scroll_offset_f64("vp").expect("vp off").1;
        assert!(
            (landed - target_jump).abs() <= 1e-3,
            "{label}/wheel landed={landed} expected={target_jump}"
        );
        for f in 0..60 {
            rt.frame(dt);
            assert_all_16_visible_bands(&rt, 0, &format!("{label}/wheel f={f}"));
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label}/wheel stationary f={f}");
        }
        assert_element_at_hits_visible_bands(&rt, 0, &format!("{label}/wheel"));

        // 3. Return to bottom, confirm re-pin, then re-enter history.
        rt.update(|_, tx| tx.scroll_to_bottom_instant("vp"));
        settle(&mut rt, dt, 16);
        assert_eq!(rt.scroll_pinned("vp"), Some(true), "{label}: must re-pin at bottom");
        rt.update(move |_, tx| tx.scroll_to_instant_f64("vp", 0.0, target_jump));
        settle(&mut rt, dt, 16);
        for f in 0..60 {
            rt.frame(dt);
            assert_all_16_visible_bands(&rt, 0, &format!("{label}/reenter f={f}"));
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label}/reenter PaintKeep f={f}");
        }
        assert_element_at_hits_visible_bands(&rt, 0, &format!("{label}/reenter"));
    }

    // 4. 3,400-row transcript + concurrent tail growth across [1.0, 1.5, 1.8125] at 60/120 Hz.
    for scale in [1.0f32, 1.5, 1.8125] {
        for hz in [60.0f64, 120.0] {
            let dt = 1.0 / hz;
            let tag = format!("transcript-3400 scale={scale} hz={hz}");
            let state = CaseFState {
                lead_count: 3_400,
                lead_h: 64.0,
                last_lead_h: 64.0,
                tail_h: 480.0,
                instant_outer: false,
            };
            let target = state.lead_total() + 16.0; // 217_616.0 > VIRTUAL_REBASE_THRESHOLD
            let mut rt = make_case_f_runtime(state, scale);
            rt.update(move |_, tx| tx.scroll_to_instant_f64("vp", 0.0, target));
            settle(&mut rt, dt, 24);
            let marker_y0 = rect_of(&rt, "band-4")[1];
            assert_all_16_visible_bands(&rt, 0, &format!("{tag} initial"));

            for step in 0..8 {
                rt.update(|s, tx| {
                    s.tail_h += 16.0;
                    tx.animated();
                });
                for f in 0..4 {
                    rt.frame(dt);
                    assert_eq!(rt.scroll_pinned("vp"), Some(false), "{tag} step={step} f={f}");
                    assert_all_16_visible_bands(&rt, 0, &format!("{tag} step={step} f={f}"));
                    let marker_y = rect_of(&rt, "band-4")[1];
                    assert!(
                        (marker_y - marker_y0).abs() <= 1.0 / scale + 1e-3,
                        "{tag} step={step} f={f}: concurrent tail growth shifted band-4 ({marker_y0} -> {marker_y})"
                    );
                    assert_eq!(rt.paint_keep_mismatches(), 0, "{tag} step={step} f={f}");
                }
            }
            assert_element_at_hits_visible_bands(&rt, 0, &tag);
        }
    }
}

// ============================================================================
// Case D — Wheel anchor double-shift (D-1) & camera_max_offset clamp (D-2)
// ============================================================================

#[derive(Clone, Copy, Debug)]
enum CaseDMode {
    /// D-1: unmeasured outer row above viewport containing a nested virtual list grows +64 pt
    /// (4 bands estimated 16 pt -> actual 32 pt) on scroll-up while `row-10` holds the outer
    /// anchor; single-owner nested anchoring must suppress the nested list's competing shift.
    OuterGrow { actual_band_h: f32 },
    /// D-2: measured outer row containing a short nested list (`extent <= viewport`,
    /// `tail = 480 pt`) where an unmeasured nested band above the viewport shrinks -64 pt.
    NestedShrink { actual_band_h: f32 },
}

#[derive(Clone, Copy)]
struct CaseDState {
    mode: CaseDMode,
}

fn case_d_view(s: &CaseDState, _: &mut Cx<CaseDState>) -> El {
    let mode = s.mode;
    let outer = match mode {
        CaseDMode::OuterGrow { actual_band_h } => col()
            .key("outer")
            .w_full()
            .growth(GrowthSpec::default())
            .instant_changes()
            .virtual_overscan(0.0, 0.0)
            .virtual_fill(VirtualFill::Eager)
            .virtual_rows_version(1u32)
            .virtual_row_estimates_version(1u32)
            .virtual_row_estimates(|_: &CaseDState, i| match i {
                10 => Some(464.0),
                11 => Some(480.0),
                _ => Some(64.0),
            })
            .virtual_rows(
                12,
                64.0,
                |_: &CaseDState, i| Cow::Owned(format!("row-{i}")),
                move |_: &CaseDState, i| match i {
                    9 => col().w_full().child(
                        col()
                            .key("inner-above")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .instant_changes()
                            .virtual_overscan(0.0, 0.0)
                            .virtual_fill(VirtualFill::Eager)
                            .virtual_rows_version(1u32)
                            .virtual_rows(
                                4,
                                16.0,
                                |_: &CaseDState, b| Cow::Owned(format!("ab-{b}")),
                                move |_: &CaseDState, _| el().w_full().h(actual_band_h).fill(BAND_COLOR_A),
                            ),
                    ),
                    10 => col()
                        .w_full()
                        .child(
                            el()
                                .key("marker")
                                .w_full()
                                .h(64.0)
                                .fill(MARKER_COLOR)
                                .child(text("Outer marker").color(Color::WHITE)),
                        )
                        .child(
                            col()
                                .key("inner")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .instant_changes()
                                .virtual_overscan(0.0, 0.0)
                                .virtual_fill(VirtualFill::Eager)
                                .virtual_rows_version(1u32)
                                .virtual_rows(
                                    12,
                                    32.0,
                                    |_: &CaseDState, b| Cow::Owned(format!("nb-{b}")),
                                    |_: &CaseDState, b| {
                                        let h = if b == 0 { 48.0 } else { 32.0 };
                                        el().w_full().h(h).fill(BAND_COLOR_B)
                                    },
                                ),
                        ),
                    11 => el().key("tail").w_full().h(480.0).fill(TAIL_COLOR),
                    _ => el().w_full().h(64.0).fill(BAND_COLOR_B),
                },
            ),
        CaseDMode::NestedShrink { actual_band_h } => col()
            .key("outer")
            .w_full()
            .growth(GrowthSpec::default())
            .instant_changes()
            .virtual_overscan(0.0, 0.0)
            .virtual_fill(VirtualFill::Eager)
            .virtual_rows_version(1u32)
            .virtual_row_estimates_version(1u32)
            .virtual_row_estimates(|_: &CaseDState, i| match i {
                0 => Some(480.0),
                1 => Some(448.0),
                _ => Some(480.0),
            })
            .virtual_rows(
                3,
                480.0,
                |_: &CaseDState, i| match i {
                    0 => Cow::Borrowed("lead"),
                    1 => Cow::Borrowed("nested-row"),
                    _ => Cow::Borrowed("tail"),
                },
                move |_: &CaseDState, i| match i {
                    0 => el().w_full().h(480.0).fill(BAND_COLOR_A),
                    1 => col().w_full().child(
                        col()
                            .key("inner")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .instant_changes()
                            .virtual_overscan(0.0, 0.0)
                            .virtual_fill(VirtualFill::Eager)
                            .virtual_rows_version(1u32)
                            .virtual_row_estimates_version(1u32)
                            .virtual_row_estimates(|_: &CaseDState, b| {
                                Some(if b == 4 { 96.0 } else { 32.0 })
                            })
                            .virtual_rows(
                                12,
                                32.0,
                                |_: &CaseDState, b| {
                                    if b == 5 {
                                        Cow::Borrowed("marker")
                                    } else {
                                        Cow::Owned(format!("nb-{b}"))
                                    }
                                },
                                move |_: &CaseDState, b| {
                                    let h = if b == 4 { actual_band_h } else { 32.0 };
                                    let fill = if b == 5 { MARKER_COLOR } else { BAND_COLOR_B };
                                    el().w_full().h(h).fill(fill)
                                },
                            ),
                    ),
                    _ => el().w_full().h(480.0).fill(TAIL_COLOR),
                },
            ),
    };
    col().key("vp").size(400.0, 480.0).scroll(ScrollSpec::default()).child(outer)
}

fn run_case_d_scenario(
    mode: CaseDMode,
    refresh_each_frame: bool,
    curve: WheelCurve,
    scale: f32,
    hz: f64,
) {
    let dt = 1.0 / hz;
    let scale_f64 = f64::from(scale);
    let tag = format!(
        "mode={mode:?} refresh={refresh_each_frame} curve={curve:?} scale={scale} hz={hz}"
    );
    let (start_off, expected_anchor_shift) = match mode {
        CaseDMode::OuterGrow { actual_band_h } => (640.0f64, f64::from(4.0 * actual_band_h - 64.0)),
        CaseDMode::NestedShrink { actual_band_h } => (704.0f64, f64::from(actual_band_h - 96.0)),
    };

    let mut rt = Runtime::new(CaseDState { mode }, case_d_view, (400.0, 480.0), Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    rt.set_paint_keep_strict(true);
    rt.set_wheel_glide(true);
    rt.set_wheel_curve(curve);
    settle(&mut rt, dt, 16);
    rt.update(move |_, tx| tx.scroll_to_instant_f64("vp", 0.0, start_off));
    settle(&mut rt, dt, 20);
    rt.pointer_move(200.0, 200.0);

    let y0 = rect_of(&rt, "marker")[1];
    let actual_start_off = rt.scroll_offset_f64("vp").expect("vp start off").1;
    assert!(
        y0.abs() <= 1.0 / scale + 1e-3,
        "{tag}: marker must start near y=0, got {y0} (start_off={actual_start_off})"
    );

    // Upward 120 pt wheel notch (+120 dy scrolls offset down, moving marker downward by +120 pt).
    rt.wheel_event(WheelEvent::new(0.0, 120.0).at(200.0, 200.0).notch(true));

    let expected_raw_target = actual_start_off + expected_anchor_shift - 120.0;
    let expected_land_off = device_pixel_f64(expected_raw_target, scale_f64);
    let expected_marker_end =
        f64::from(y0) + (actual_start_off + expected_anchor_shift - expected_land_off);

    let mut prev_y = y0;
    let mut first_move_step: Option<f32> = None;
    let mut saw_landing_snap = false;
    let max_frames = (hz * 1.2).round() as usize;

    for f in 0..max_frames {
        if refresh_each_frame {
            rt.update(|_, _| {});
        }
        rt.frame(dt);
        assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch at f={f}");

        let cur_y = rect_of(&rt, "marker")[1];
        if first_move_step.is_none() && cur_y > y0 + 1e-3 {
            first_move_step = Some(cur_y - y0);
        }

        let is_exact_landing_snap = !saw_landing_snap
            && expected_land_off > expected_raw_target + 1e-9
            && f64::from(cur_y) <= f64::from(prev_y)
            && (f64::from(cur_y) - expected_marker_end).abs() <= 1.0 / (32.0 * scale_f64) + 1e-3;
        if is_exact_landing_snap {
            saw_landing_snap = true;
        } else {
            assert!(
                cur_y >= prev_y - 1e-4,
                "{tag}: marker reversed upward at f={f} ({prev_y:.4} -> {cur_y:.4})"
            );
        }
        prev_y = cur_y;
        if !rt.animating && f > 6 {
            break;
        }
    }

    let step = first_move_step.unwrap_or_else(|| panic!("{tag}: marker never moved"));
    if curve == WheelCurve::Chromium && (scale - 1.0).abs() < 1e-6 && (hz - 60.0).abs() < 1e-6 {
        assert!(
            (step - 1.625).abs() <= 0.05,
            "{tag}: expected first Chromium 1x/60Hz step ~+1.625 pt, got {step:.4}"
        );
    } else {
        assert!(step > 0.0, "{tag}: first moving step must be positive, got {step:.4}");
    }

    let final_off = rt.scroll_offset_f64("vp").expect("vp final off").1;
    assert!(
        (final_off - expected_land_off).abs() <= 1e-2,
        "{tag}: final scroll offset={final_off:.4} expected={expected_land_off:.4} (start={actual_start_off:.4}, shift={expected_anchor_shift:.4})"
    );
    let final_y = rect_of(&rt, "marker")[1];
    let travel = f64::from(final_y - y0);
    let expected_travel = actual_start_off + expected_anchor_shift - expected_land_off;
    assert!(
        (travel - expected_travel).abs() <= 1e-2,
        "{tag}: net marker travel={travel:.4} expected={expected_travel:.4} (final_y={final_y:.4})"
    );
    if (scale - 1.0).abs() < 1e-6 {
        assert!(
            (travel - 120.0).abs() <= 1e-3,
            "{tag}: 1x scale net marker travel must be exact +120.0 pt, got {travel:.4}"
        );
    }
}

#[test]
fn case_d_wheel_notch_preserves_direction_and_120pt_travel_across_nested_remeasurement() {
    let modes = [
        CaseDMode::OuterGrow { actual_band_h: 32.0 },    // D-1: unmeasured outer row grows +64 pt
        CaseDMode::OuterGrow { actual_band_h: 16.0 },    // D-1 exact-estimate control
        CaseDMode::NestedShrink { actual_band_h: 32.0 }, // D-2: short nested list shrinks -64 pt
        CaseDMode::NestedShrink { actual_band_h: 96.0 }, // D-2 exact-estimate control
    ];
    for mode in modes {
        for refresh_each_frame in [true, false] {
            for curve in [WheelCurve::Chromium, WheelCurve::FastStart] {
                for scale in [1.0f32, 1.8, 1.98] {
                    for hz in [60.0f64, 120.0] {
                        run_case_d_scenario(mode, refresh_each_frame, curve, scale, hz);
                    }
                }
            }
        }
    }
}

/// A reply keeps wrapping while a long return is slowing down. Its footer
/// must arrive once, even when another line arrives just before the pin.
#[test]
fn streaming_during_a_return_does_not_push_the_footer_back_down() {
    tail_return(false, false);
}

#[test]
fn an_arriving_step_during_a_return_does_not_push_the_footer_back_down() {
    tail_return(true, false);
}

#[test]
fn following_the_edge_keeps_a_growing_footer_in_step_with_the_return() {
    tail_return(false, true);
    tail_return(true, true);
}

fn tail_return(steps: bool, follow_edge: bool) {
    fn view(state: &(bool, usize), _: &mut Cx<(bool, usize)>) -> El {
        let (steps, count) = *state;
        let last = 59 + if steps { count } else { 0 };
        let h = 44.0 + if steps { 0.0 } else { count as f32 * 22.0 };
        let rows = col().key("rows").w_full().growth(GrowthSpec::default())
            .virtual_rows_version(count as u32)
            .virtual_rows(last + 1, 44.0, move |_: &(bool, usize), i| {
                if i == last { "tail".into() } else { format!("row-{i}").into() }
            }, move |_: &(bool, usize), i| {
                match i {
                    58 => el().w_full().h(h).streaming(!steps),
                    _ if i == last => col().w_full().h(44.0).child(el().key("footer").h(30.0)),
                    _ => el().w_full().h(44.0),
                }
            });
        col().key("view").size(400.0, 480.0).scroll(ScrollSpec::stick_bottom()).child(rows)
    }
    let mut rt = Runtime::new((steps, 0usize), view, (400.0, 480.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.instant();
        tx.release_stick_bottom("view");
        tx.scroll_to("view", 0.0, 300.0);
    });
    let step = 1.0 / 120.0;
    for _ in 0..10 { rt.frame(step); }
    assert_eq!(rt.scroll_at_bottom("view"), Some(false));
    rt.update(|_, tx| {
        tx.animated();
        if follow_edge { tx.follow_edge(); }
        tx.scroll_to_glide("view", 0.0, f32::MAX, rune::ScrollGlide::new()
            .spring(rune::Spring::new(0.225, 0.0)).pre_jump(false));
    });
    for _ in 0..37 { rt.frame(step); }
    let mut y = rt.presented("footer").unwrap().0[1];
    assert!(y > 436.5 && y < 465.0, "expected a moving tail, got {y}");
    for tick in 0..200 {
        if matches!(tick, 0 | 14 | 32) {
            rt.update(|state, tx| { state.1 += 1; tx.animated(); });
        }
        rt.frame(step);
        let next = rt.presented("footer").unwrap().0[1];
        assert!(next <= y + 0.1, "footer reversed at {tick}: {y} -> {next}");
        y = next;
    }
    assert!((y - 436.0).abs() < 0.1, "landed at {y}");
    assert_eq!(rt.scroll_at_bottom("view"), Some(true));
    assert!(!rt.animating());
}
