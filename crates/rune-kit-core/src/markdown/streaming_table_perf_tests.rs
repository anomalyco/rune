//! Regression tests proving streaming Markdown with many settled 18x9 GFM tables inside
//! `virtual_rows` (`GrowthSpec` + `ScrollSpec { stick_bottom: true }`) stays `O(1)` in block
//! builds, text-layout visits, and `PaintKeep` misses across scales (`anomalyco/rune#8061`).

use std::borrow::Cow;
use std::fmt::Write as _;

use rune::{Env, FontSmoothing, GROWTH, GrowthSpec, Runtime, ScrollSpec, StreamEdge, col, edge};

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

fn measure_streaming_tables(
    table_count: usize,
    scale: f32,
    windfoil_outline_glide: bool,
    copies: bool,
) -> (usize, usize, u32, u32) {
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

    let dt = 1.0 / 60.0;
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
        rt.update(move |s, _| {
            if step == 4 {
                s.src.push_str(" wrapping_segment_alpha wrapping_segment_beta wrapping_segment_gamma");
            } else {
                write!(s.src, " w{step}").unwrap();
            }
        });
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
