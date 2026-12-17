//! Regression tests proving streaming Markdown with many settled 18x9 GFM tables inside
//! `virtual_rows` (`GrowthSpec` + `ScrollSpec { stick_bottom: true }`) stays `O(1)` in block
//! builds, text-layout visits, and `PaintKeep` misses across scales (`anomalyco/rune#8061`).

use std::borrow::Cow;
use std::fmt::Write as _;

use rune::render::Instance;
use rune::{
    ElementInfo, Env, FontSmoothing, GROWTH, GrowthSpec, Runtime, ScrollSpec, StreamEdge,
    WheelEvent, col, edge,
};

use super::memo::{block_builds, reset_block_builds};
use super::*;

fn make_settled_tables_markdown(table_count: usize) -> String {
    let mut src = String::with_capacity(table_count * 2_400 + 256);
    for t in 0..table_count {
        writeln!(src, "| C0 | C1 | C2 | C3 | C4 | C5 | C6 | C7 | C8 |").unwrap();
        writeln!(src, "|---|---|---|---|---|---|---|---|---|").unwrap();
        for r in 0..18 {
            writeln!(
                src,
                "| T{t:02}R{r:02} | v1 | v2 | v3 | v4 | v5 | v6 | v7 | v8 |"
            )
            .unwrap();
        }
        src.push('\n');
    }
    src.push_str("Streaming tail summary: alpha beta gamma");
    src
}

struct StreamTableState {
    src: String,
    style: MarkdownStyle,
}

fn make_streaming_runtime(
    table_count: usize,
    scale: f32,
    windfoil_outline_glide: bool,
    copies: bool,
) -> Runtime<StreamTableState> {
    let view = |_: &StreamTableState, _: &mut rune::Cx<StreamTableState>| {
        let gspec = GrowthSpec {
            spring: GROWTH,
            edge: StreamEdge { mask_max: 0.0, floor: 0.0, ..edge::FEATHER },
        };
        col()
            .key("vp")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: true })
            .child(
                col()
                    .key("turns")
                    .w_full()
                    .growth(gspec)
                    .virtual_rows(
                        1,
                        240.0,
                        |_: &StreamTableState, _| Cow::Borrowed("turn-0"),
                        |s: &StreamTableState, _| {
                            col().key("turn-0").w_full().streaming(true).child(
                                Markdown::new(s.src.as_str())
                                    .streaming(true)
                                    .render(&s.style)
                                    .key("md"),
                            )
                        },
                    ),
            )
    };

    let style = MarkdownStyle::neutral(true).text_width(920.0);
    let mut rt = Runtime::new(
        StreamTableState { src: make_settled_tables_markdown(table_count), style },
        view,
        (960.0, 640.0),
        Env::new(true, scale),
    );
    if windfoil_outline_glide {
        rt.set_system_reduced_motion(false);
        rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
        rt.set_outline_gliding(true);
        assert!(rt.outline_gliding(), "k={table_count} scale={scale}: expected outline_gliding=true");
    }
    if copies {
        rt.set_paint_keep_copies(true);
    } else {
        rt.set_paint_keep_strict(true);
    }
    rt
}

fn apply_stream_step(rt: &mut Runtime<StreamTableState>, step: usize) {
    rt.update(move |s, _| {
        if step == 4 {
            s.src.push_str(" wrapping_segment_alpha wrapping_segment_beta wrapping_segment_gamma");
        } else {
            write!(s.src, " w{step}").unwrap();
        }
    });
}

fn measure_streaming_tables(
    table_count: usize,
    scale: f32,
    windfoil_outline_glide: bool,
    copies: bool,
) -> (usize, usize, u32, u32) {
    let dt = 1.0 / 60.0;
    let mut rt = make_streaming_runtime(table_count, scale, windfoil_outline_glide, copies);

    // Mount and settle the initial K tables at the bottom of the scrollport.
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(dt);
    assert_eq!(rt.paint_keep_mismatches(), 0, "k={table_count} scale={scale}: initial settle");

    // Trigger active streaming growth (new paragraph line + advancing growth_bottom) and warm up.
    rt.update(|s, _| s.src.push_str("\n\nActive streaming paragraph: token0 token1 token2"));
    rt.frame(dt);
    assert_eq!(rt.paint_keep_mismatches(), 0, "k={table_count} scale={scale}: warmup append");

    let mut total_builds = 0usize;
    let mut max_text_visited = 0usize;
    let mut max_misses = 0u32;
    let mut min_hits = u32::MAX;

    // Exercise both mid-line (`ddy == 0`) tokens and line-wrapping growth frames while `growth_bottom`
    // advances beneath the K settled 18x9 GFM tables.
    for step in 0..8usize {
        reset_block_builds();
        apply_stream_step(&mut rt, step);
        rt.frame(dt);
        total_builds += block_builds();
        assert_eq!(
            rt.paint_keep_mismatches(),
            0,
            "k={table_count} scale={scale} step={step}: strict PaintKeep mismatch"
        );
        max_text_visited = max_text_visited.max(rt.stats.layout_text_visited_nodes);
        let counts = rt.frame_cache_counts();
        max_misses = max_misses.max(counts.paint_misses);
        min_hits = min_hits.min(counts.paint_hits);
    }

    (total_builds, max_text_visited, max_misses, min_hits)
}

fn instance_bits(inst: &Instance) -> [[u32; 4]; 8] {
    [
        inst.rect.map(f32::to_bits),
        inst.radii.map(f32::to_bits),
        inst.fill.map(f32::to_bits),
        inst.border.map(f32::to_bits),
        inst.params.map(f32::to_bits),
        inst.uv.map(f32::to_bits),
        inst.clip.map(f32::to_bits),
        inst.fade,
    ]
}

fn near_f32(a: f32, b: f32, pow2: bool) -> bool {
    if !a.is_finite() || !b.is_finite() {
        return a.to_bits() == b.to_bits();
    }
    if pow2 {
        a == b
    } else {
        let mag = a.abs().max(b.abs());
        let ulp = if mag < f32::MAX { mag.next_up() - mag } else { mag - mag.next_down() };
        (a - b).abs() <= 1e-4_f32.max(4.0 * ulp)
    }
}

fn assert_frame_parity(
    copy: &Runtime<StreamTableState>,
    fresh: &Runtime<StreamTableState>,
    scale: f32,
    label: &str,
) {
    assert_eq!(
        copy.instances.len(),
        fresh.instances.len(),
        "scale={scale} {label}: instance count diverged ({} vs {})",
        copy.instances.len(),
        fresh.instances.len(),
    );
    for (idx, (a, b)) in copy.instances.iter().zip(&fresh.instances).enumerate() {
        assert_eq!(
            instance_bits(a),
            instance_bits(b),
            "scale={scale} {label}: instance[{idx}] diverged ({a:?} vs {b:?})",
        );
    }

    let pow2 = scale == 1.0 || scale == 2.0 || scale == 4.0;
    let copy_els: Vec<ElementInfo> = copy.elements();
    let fresh_els: Vec<ElementInfo> = fresh.elements();
    assert_eq!(
        copy_els.len(),
        fresh_els.len(),
        "scale={scale} {label}: element count diverged ({} vs {})",
        copy_els.len(),
        fresh_els.len(),
    );
    for (idx, (a, b)) in copy_els.iter().zip(&fresh_els).enumerate() {
        assert_eq!(a.path, b.path, "scale={scale} {label}: element[{idx}] path diverged");
        assert_eq!(a.key, b.key, "scale={scale} {label}: element[{idx}] key diverged");
        assert_eq!(a.text, b.text, "scale={scale} {label}: element[{idx}] text diverged");
        assert_eq!(a.exiting, b.exiting, "scale={scale} {label}: element[{idx}] exiting diverged");
        assert_eq!(a.moving, b.moving, "scale={scale} {label}: element[{idx}] moving diverged");
        assert_eq!(a.scrolling, b.scrolling, "scale={scale} {label}: element[{idx}] scrolling diverged");
        assert_eq!(a.text_cut, b.text_cut, "scale={scale} {label}: element[{idx}] text_cut diverged");
        assert_eq!(
            a.opacity.to_bits(),
            b.opacity.to_bits(),
            "scale={scale} {label}: element[{idx}] opacity diverged",
        );
        assert_eq!(a.scrolled, b.scrolled, "scale={scale} {label}: element[{idx}] scrolled diverged");
        assert!(
            (0..4).all(|c| near_f32(a.rect[c], b.rect[c], pow2)),
            "scale={scale} {label}: element[{idx}] ({}) rect diverged ({:?} vs {:?})",
            a.path,
            a.rect,
            b.rect,
        );
        assert!(
            (0..4).all(|c| near_f32(a.visible[c], b.visible[c], pow2)),
            "scale={scale} {label}: element[{idx}] ({}) visible diverged ({:?} vs {:?})",
            a.path,
            a.visible,
            b.visible,
        );
    }
}

fn cell_visible_height(rt: &Runtime<StreamTableState>, needle: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains(needle)))
        .unwrap_or_else(|| panic!("missing table cell text {needle:?}"))
        .visible[3]
}

fn assert_streaming_tables_o1(scale: f32, windfoil_outline_glide: bool, copies: bool) {
    let mode = if windfoil_outline_glide { "windfoil-glide" } else { "default" };
    let exec = if copies { "copy" } else { "strict" };
    let (builds_2, text_vis_2, misses_2, hits_2) =
        measure_streaming_tables(2, scale, windfoil_outline_glide, copies);
    let (builds_20, text_vis_20, misses_20, hits_20) =
        measure_streaming_tables(20, scale, windfoil_outline_glide, copies);

    assert_eq!(builds_2, 0, "scale={scale} mode={mode} exec={exec}: K=2 settled tables must not rebuild");
    assert_eq!(builds_20, 0, "scale={scale} mode={mode} exec={exec}: K=20 settled tables must not rebuild");
    assert!(
        text_vis_20 <= text_vis_2 + 4,
        "scale={scale} mode={mode} exec={exec}: layout_text_visited_nodes must stay O(1) (K=2: {text_vis_2}, K=20: {text_vis_20})"
    );
    assert!(
        misses_20 <= misses_2 + 64,
        "scale={scale} mode={mode} exec={exec}: PaintKeep misses must stay O(1) across K=2 ({misses_2}) vs K=20 ({misses_20})"
    );
    assert!(
        hits_20 > hits_2 + 1_500,
        "scale={scale} mode={mode} exec={exec}: K=20 extra settled tables must hit PaintKeep (K=2 hits={hits_2}, K=20 hits={hits_20})"
    );
}

#[test]
fn streaming_multi_table_markdown_stays_o1_across_scales() {
    for scale in [1.0_f32, 1.5, 2.0] {
        assert_streaming_tables_o1(scale, false, false);
    }
}

#[test]
fn streaming_multi_table_markdown_stays_o1_with_outline_gliding_across_scales() {
    // Exercise Windfoil with `outline_gliding = true` (matching Linux/Windows defaults even on
    // macOS, where `FontSmoothing::default()` is `FontSmoothing::On`) under both strict
    // self-check and live `copy_shifted` replay across `[false, false] <-> [false, true]`
    // `rigid_gliding` transitions.
    for scale in [1.0_f32, 1.5, 2.0] {
        assert_streaming_tables_o1(scale, true, false);
        assert_streaming_tables_o1(scale, true, true);
    }
}

#[test]
fn streaming_multi_table_offscreen_replay_matches_fresh_when_scrolled_onscreen() {
    let dt = 1.0 / 60.0;
    let table_count = 8usize;
    for scale in [1.0_f32, 1.5, 2.0] {
        // `copy` executes live `copy_shifted` replay across `rigid_gliding` transitions; in debug
        // builds `fresh` (`force_copy == false`, `strict == true`) paints every node freshly and
        // self-checks every candidate.
        let mut copy = make_streaming_runtime(table_count, scale, true, true);
        let mut fresh = make_streaming_runtime(table_count, scale, true, false);

        for rt in [&mut copy, &mut fresh] {
            rt.frame(0.0);
            rt.settle_all();
            rt.frame(dt);
            rt.update(|s, _| s.src.push_str("\n\nActive streaming paragraph: token0 token1 token2"));
            rt.frame(dt);
        }
        assert_eq!(fresh.paint_keep_mismatches(), 0, "scale={scale}: warmup mismatch");
        assert_frame_parity(&copy, &fresh, scale, "warmup");

        let mut min_copy_hits = u32::MAX;
        for step in 0..8usize {
            apply_stream_step(&mut copy, step);
            apply_stream_step(&mut fresh, step);
            copy.frame(dt);
            fresh.frame(dt);
            min_copy_hits = min_copy_hits.min(copy.frame_cache_counts().paint_hits);
            assert_eq!(fresh.paint_keep_mismatches(), 0, "scale={scale} step={step}: mismatch");
            assert_frame_parity(&copy, &fresh, scale, &format!("stream step={step}"));
        }
        assert!(
            min_copy_hits > 1_000,
            "scale={scale}: expected live offscreen copy_shifted hits, got min={min_copy_hits}",
        );
        assert_eq!(cell_visible_height(&copy, "T00R00"), 0.0, "scale={scale}: T00 must start offscreen");
        assert_eq!(cell_visible_height(&fresh, "T00R00"), 0.0, "scale={scale}: T00 must start offscreen");

        // Scroll reused offscreen tables back onscreen: mid-stack jump, smooth upward wheel glide
        // (keeping `rigid_gliding` active while re-entering the viewport), then top jump to T00.
        for rt in [&mut copy, &mut fresh] {
            rt.update(|_, tx| tx.scroll_to_y("vp", 600.0));
            rt.frame(dt);
        }
        assert_eq!(fresh.paint_keep_mismatches(), 0, "scale={scale}: scroll mid mismatch");
        assert_frame_parity(&copy, &fresh, scale, "scroll mid");

        for rt in [&mut copy, &mut fresh] {
            rt.wheel_event(WheelEvent::new(0.0, 120.0).at(480.0, 320.0));
        }
        for w in 0..4usize {
            copy.frame(dt);
            fresh.frame(dt);
            assert_eq!(fresh.paint_keep_mismatches(), 0, "scale={scale} wheel={w}: mismatch");
            assert_frame_parity(&copy, &fresh, scale, &format!("wheel step={w}"));
        }

        for rt in [&mut copy, &mut fresh] {
            rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
            rt.frame(dt);
        }
        assert_eq!(fresh.paint_keep_mismatches(), 0, "scale={scale}: scroll top mismatch");
        assert!(!copy.instances.is_empty(), "scale={scale}: expected visible instances at top");
        assert!(cell_visible_height(&copy, "T00R00") > 0.0, "scale={scale}: T00 must be onscreen in copy");
        assert!(cell_visible_height(&fresh, "T00R00") > 0.0, "scale={scale}: T00 must be onscreen in fresh");
        assert_frame_parity(&copy, &fresh, scale, "scroll top");

        // Re-enable strict self-check directly on `copy` (retaining its rebased PaintKeep tables)
        // across both a shifted nudge and a stationary frame so `check_shifted` and `keep_check`
        // validate its replayed metadata directly.
        copy.set_paint_keep_copies(false);
        copy.set_paint_keep_strict(true);
        for rt in [&mut copy, &mut fresh] {
            rt.update(|_, tx| tx.scroll_to_y("vp", 40.0));
            rt.frame(dt);
            rt.frame(dt);
        }
        assert_eq!(copy.paint_keep_mismatches(), 0, "scale={scale}: copy strict recheck mismatch");
        assert_eq!(fresh.paint_keep_mismatches(), 0, "scale={scale}: fresh strict recheck mismatch");
        assert_frame_parity(&copy, &fresh, scale, "strict recheck");
    }
}
