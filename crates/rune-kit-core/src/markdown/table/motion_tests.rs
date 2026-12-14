use rune::runtime::ElementInfo;
use rune::{Color, Cx, Env, GrowthSpec, PillStyle, Runtime, col};

use super::super::*;

mod arrival_tests;
mod entry_tests;

struct StreamDoc {
    src: String,
    style: MarkdownStyle,
    width: f32,
    streaming: bool,
    streaming_motion: bool,
    scroll_wide: bool,
}

fn stream_view(d: &StreamDoc, _: &mut Cx<StreamDoc>) -> El {
    col().w_full().h_full().child(
        col().key("stack").w_full().growth(GrowthSpec::default()).child(
            col().key("reply").w(d.width).streaming(d.streaming && d.streaming_motion).child(
                Markdown::new(d.src.as_str())
                    .streaming(d.streaming)
                    .streaming_motion(d.streaming_motion)
                    .scroll_wide(d.scroll_wide)
                    .render(&d.style)
                    .key("md"),
            ),
        ),
    )
}

fn new_rt(d: StreamDoc, scale: f32) -> Runtime<StreamDoc> {
    let vw = (d.width + 40.0).max(480.0);
    let mut rt = Runtime::new(d, stream_view, (vw, 800.0), Env::new(true, scale));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt
}

fn by_suffix<S>(rt: &Runtime<S>, suffix: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

fn by_key<S>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn table_outer<S>(rt: &Runtime<S>) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.role == "table")
        .expect("missing role=table outer element")
}

/// Horizontal `(left, right)` glyph ink bounds in logical points inside `cell`.
fn cell_ink_bounds<S>(rt: &Runtime<S>, cell: [f32; 4], scale: f32, label: &str) -> (f32, f32) {
    let [x, y, w, h] = cell.map(|v| v * scale);
    let glyphs: Vec<_> = rt
        .instances
        .iter()
        .filter(|i| {
            i.params[1] == rune::render::KIND_GLYPH
                && i.rect[1] >= y - scale
                && i.rect[1] + i.rect[3] <= y + h + scale
                && i.rect[0] + i.rect[2] * 0.5 >= x
                && i.rect[0] + i.rect[2] * 0.5 <= x + w
        })
        .collect();
    assert!(!glyphs.is_empty(), "{label}: glyphs vanished or clipped inside {cell:?}");
    let left = glyphs.iter().map(|i| i.rect[0] / scale).fold(f32::MAX, f32::min);
    let right = glyphs.iter().map(|i| (i.rect[0] + i.rect[2]) / scale).fold(f32::MIN, f32::max);
    (left, right)
}

/// Applies an unprompted-equivalent streaming update (`tx.instant()`, which matches
/// `Commit::Unprompted` in a windowed app: `snaps() == true`, `lands() == false`, `keeps_flights == true`).
fn push_chunk(rt: &mut Runtime<StreamDoc>, chunk: &str) {
    rt.update(|d, tx| {
        tx.instant();
        d.src.push_str(chunk);
    });
}

#[test]
fn progressive_row_widening_glides_outer_frame_rules_card_and_columns_in_lockstep() {
    let dt = 1.0 / 120.0;

    // 1. Default hugging outlined table (`!scroll_wide`, `!table_full_width`): outer `frame`,
    //    `th` header fill, `s{i}` rules, and `c{j}` cells must all glide together with zero seam.
    {
        let mut rt = new_rt(
            StreamDoc {
                src: "| Key | Value |\n|---|---|\n| a | 1 |\n".to_owned(),
                style: MarkdownStyle::neutral(true),
                width: 680.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: false,
            },
            1.0,
        );
        let w0 = table_outer(&rt).rect[2];
        let c0_start = by_suffix(&rt, "/th/c0").rect[2];

        // Partial wide row without newline keeps both outer frame and columns still.
        push_chunk(&mut rt, "| crates/rune-kit/src/markdown/table.rs | smooth width glide");
        rt.frame(dt);
        assert!((table_outer(&rt).rect[2] - w0).abs() < 0.05, "incomplete row must not widen outer frame");
        assert!((by_suffix(&rt, "/th/c0").rect[2] - c0_start).abs() < 0.05, "incomplete row must not widen column");

        // Completing the row (even when the chunk ends right on `\n`, flipping `t.open` to false!)
        // smoothly springs outer frame, rules, and columns together across multiple frames.
        push_chunk(&mut rt, " |\n");
        rt.frame(dt);
        let target_w = table_outer(&rt).target[2];
        let target_c0 = by_suffix(&rt, "/th/c0").target[2];
        assert!(target_w > w0 + 140.0, "target outer width grew: {w0} -> {target_w}");

        let mut prev_w = w0;
        let mut prev_c0 = c0_start;
        let mut mid_frames = 0usize;
        for step in 0..120 {
            let outer = table_outer(&rt).rect;
            let th = by_key(&rt, "th").rect;
            let s0 = by_key(&rt, "s0").rect;
            let c0 = by_suffix(&rt, "/th/c0").rect;
            let c1 = by_suffix(&rt, "/th/c1").rect;

            if step == 0 {
                assert!(
                    outer[2] > w0 + 0.5 && outer[2] < w0 + (target_w - w0) * 0.35,
                    "frame 1 outer width must interpolate smoothly rather than snap: w0={w0} w1={} target={target_w}",
                    outer[2]
                );
                assert!(
                    c0[2] > c0_start + 0.5 && c0[2] < c0_start + (target_c0 - c0_start) * 0.35,
                    "frame 1 column 0 must interpolate smoothly rather than snap: c0_0={c0_start} c0_1={} target={target_c0}",
                    c0[2]
                );
            }
            assert!(outer[2] + 0.02 >= prev_w, "step {step}: outer width reversed ({prev_w} -> {})", outer[2]);
            assert!(c0[2] + 0.02 >= prev_c0, "step {step}: column 0 width reversed ({prev_c0} -> {})", c0[2]);
            // Zero border/fill/rule detachment on every mid-flight frame (0.5 pt inset on each side).
            assert!(
                (th[2] - (outer[2] - 1.0)).abs() < 0.15,
                "step {step}: header fill detached from outer outline (th={} outer={})",
                th[2],
                outer[2]
            );
            assert!(
                (s0[2] - (outer[2] - 1.0)).abs() < 0.15,
                "step {step}: horizontal rule s0 detached from outer outline (s0={} outer={})",
                s0[2],
                outer[2]
            );
            assert!(
                ((c0[2] + c1[2]) - th[2]).abs() < 0.15,
                "step {step}: cells detached from row width (c0+c1={} th={})",
                c0[2] + c1[2],
                th[2]
            );
            if outer[2] < target_w - 1.0 {
                mid_frames += 1;
            }
            prev_w = outer[2];
            prev_c0 = c0[2];
            rt.frame(dt);
        }
        assert!(mid_frames >= 6, "expected multi-frame outer glide, got only {mid_frames} mid-flight frames");
        assert!((table_outer(&rt).rect[2] - target_w).abs() < 0.2, "outer width settled at target");
        assert!(!rt.animating, "hugging outlined table must rest at 0 Hz after settling");
    }

    // 2. Hugging `scroll_wide(true)` card table (`decor` + stationary `tb` via `span_y_of("tbc")` + `tbc`):
    //    `tb` stays inset 2 pt inside `decor` on every animation frame with zero horizontal detachment.
    {
        let k = Kit::neutral(true);
        let style = MarkdownStyle::from_kit(&k).table_card(&k).table_full_width(false).text_width(680.0);
        let mut rt = new_rt(
            StreamDoc {
                src: "| Col A | Col B |\n|---|---|\n| x | y |\n".to_owned(),
                style,
                width: 680.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: true,
            },
            2.0,
        );
        let d0 = table_outer(&rt).rect[2];
        push_chunk(&mut rt, "| wide_card_column_identifier_alpha | second_column_beta_value |\n");
        rt.frame(dt);
        let d_target = table_outer(&rt).target[2];
        assert!(d_target > d0 + 120.0 && d_target < 680.0, "card table widened within column: {d0} -> {d_target}");

        let mut mid = 0usize;
        for step in 0..120 {
            let decor = table_outer(&rt).rect;
            let tb = by_key(&rt, "tb").rect;
            let vp = by_key(&rt, "scroll").rect;
            let th = by_key(&rt, "th").rect;
            let tbc = by_key(&rt, "tbc").rect;

            if step == 0 {
                assert!(decor[2] > d0 + 0.5 && decor[2] < d0 + (d_target - d0) * 0.35, "decor glided on frame 1: {}", decor[2]);
            }
            assert!((tb[0] - (decor[0] + 2.0)).abs() < 0.15, "step {step}: tb left inset drifted ({tb:?} vs {decor:?})");
            assert!((tb[2] - (decor[2] - 4.0)).abs() < 0.15, "step {step}: tb width detached from decor ({tb:?} vs {decor:?})");
            assert!((vp[2] - (decor[2] - 4.0)).abs() < 0.15, "step {step}: scroll viewport detached from decor ({vp:?} vs {decor:?})");
            assert!((th[2] - tbc[2]).abs() < 0.15, "step {step}: header and tbc widths diverged ({th:?} vs {tbc:?})");
            if decor[2] < d_target - 1.0 {
                mid += 1;
            }
            rt.frame(dt);
        }
        assert!(mid >= 6, "card table outer decor glided across {mid} frames");
        assert!(!rt.animating, "card table must rest at 0 Hz after settling");
    }

    // 3. Centered breakout card table (`prose_width` + `prose_center`): `decor.x` and `decor.w`
    //    glide symmetrically outward while keeping the table's horizontal center locked.
    {
        let k = Kit::neutral(true);
        let style = MarkdownStyle::from_kit(&k)
            .table_card(&k)
            .text_width(840.0)
            .prose_width(360.0)
            .prose_center(true);
        let mut rt = new_rt(
            StreamDoc {
                src: "| Name | Note |\n|---|---|\n| Ada | ok |\n".to_owned(),
                style,
                width: 840.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: true,
            },
            2.0,
        );
        let d0 = table_outer(&rt).rect;
        assert!((d0[2] - 360.0).abs() < 0.5 && (d0[0] - 240.0).abs() < 0.5, "starts at 360pt centered at x=240: {d0:?}");

        push_chunk(&mut rt, "| breakout_identifier_column_alpha_beta | breakout_description_column_gamma_delta_epsilon |\n");
        rt.frame(dt);
        let d_target = table_outer(&rt).target;
        assert!(d_target[2] > 500.0 && d_target[2] < 840.0, "breaks out past 360pt prose measure: {d_target:?}");

        for step in 0..120 {
            let d = table_outer(&rt).rect;
            if step == 0 {
                assert!(d[0] < 239.5 && d[0] > d_target[0] + 30.0, "centered x glides left instead of snapping: {d:?}");
            }
            let center_x = d[0] + d[2] * 0.5;
            assert!((center_x - 420.0).abs() < 0.5, "step {step}: symmetric breakout center drifted to {center_x} ({d:?})");
            rt.frame(dt);
        }
        assert!((table_outer(&rt).rect[2] - d_target[2]).abs() < 0.2);
        assert!(!rt.animating, "centered breakout table must rest at 0 Hz after settling");
    }
}

#[test]
fn closing_table_glides_widest_last_row_preserves_mid_flight_spring_and_handles_eof_stream_end() {
    let dt = 1.0 / 120.0;

    // A. Widest last row closed by `\n\nTrailing paragraph.` (`t.open: true -> false`).
    {
        let mut rt = new_rt(
            StreamDoc {
                src: "| Stage | Detail |\n|---|---|\n| init | ok |\n| final_widest_row_in_the_entire_table_by_far | done".to_owned(),
                style: MarkdownStyle::neutral(true),
                width: 680.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: false,
            },
            1.0,
        );
        let w_before_close = table_outer(&rt).rect[2];
        let c0_before_close = by_suffix(&rt, "/th/c0").rect[2];

        // Close the table and start a trailing paragraph (`t.open` flips `true -> false`).
        push_chunk(&mut rt, " |\n\nAll checks passed.\n");
        rt.frame(dt);
        let w_target = table_outer(&rt).target[2];
        let c0_target = by_suffix(&rt, "/th/c0").target[2];
        assert!(w_target > w_before_close + 150.0, "widest last row measured on table close: {w_before_close} -> {w_target}");

        let w_frame1 = table_outer(&rt).rect[2];
        let c0_frame1 = by_suffix(&rt, "/th/c0").rect[2];
        assert!(
            w_frame1 > w_before_close + 0.5 && w_frame1 < w_before_close + (w_target - w_before_close) * 0.35,
            "closing table must glide outer width rather than snap: before={w_before_close} frame1={w_frame1} target={w_target}"
        );
        assert!(
            c0_frame1 > c0_before_close + 0.5 && c0_frame1 < c0_before_close + (c0_target - c0_before_close) * 0.35,
            "closing table must glide column width rather than snap: before={c0_before_close} frame1={c0_frame1} target={c0_target}"
        );
        for _ in 0..120 {
            rt.frame(dt);
        }
        assert!((table_outer(&rt).rect[2] - w_target).abs() < 0.2);
        assert!((by_suffix(&rt, "/th/c0").rect[2] - c0_target).abs() < 0.2);
        assert!(!rt.animating, "closed table must rest at 0 Hz after settling");
    }

    // B. Earlier row's `0.20 s` spring is mid-flight when `t.open` flips `true -> false`:
    //    closing the table must never cancel or snap the in-flight spring.
    {
        let mut rt = new_rt(
            StreamDoc {
                src: "| A | B |\n|---|---|\n| very_wide_row_zero_already_arriving | 1".to_owned(),
                style: MarkdownStyle::neutral(true),
                width: 680.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: false,
            },
            1.0,
        );
        let w0 = table_outer(&rt).rect[2];
        // Settle row 0 and begin row 1 so `t.open` stays true while row 0's spring launches.
        push_chunk(&mut rt, " |\n| short | 2");
        rt.frame(dt);
        rt.frame(dt);
        let w_mid = table_outer(&rt).rect[2];
        let w_target = table_outer(&rt).target[2];
        assert!(w_mid > w0 + 5.0 && w_target - w_mid > 80.0, "spring is mid-flight: w0={w0} w_mid={w_mid} target={w_target}");

        // Now close the table (`t.open` flips `true -> false`) while >80pt remains on the spring.
        push_chunk(&mut rt, " |\n\nClosed.\n");
        rt.frame(dt);
        let w_after_close = table_outer(&rt).rect[2];
        assert!(
            w_after_close > w_mid && (w_after_close - w_mid) < 30.0 && w_target - w_after_close > 50.0,
            "closing table mid-flight must keep spring velocity continuous without snapping: w_mid={w_mid} after={w_after_close} target={w_target}"
        );
        for _ in 0..120 {
            rt.frame(dt);
        }
        assert!((table_outer(&rt).rect[2] - w_target).abs() < 0.2);
        assert!(!rt.animating, "mid-flight closed table must rest at 0 Hz after settling");
    }

    // C. Stream finishes (`streaming: true -> false`) right after the final widest row completes
    //    with `\n`: the in-flight `0.20 s` outer + column springs continue smoothly to target
    //    without snapping when `streaming` turns off.
    {
        let mut rt = new_rt(
            StreamDoc {
                src: "| A | B |\n|---|---|\n| s | 1 |\n| widest_final_row_right_before_stream_end | 2".to_owned(),
                style: MarkdownStyle::neutral(true),
                width: 680.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: false,
            },
            1.0,
        );
        let w_open = table_outer(&rt).rect[2];
        push_chunk(&mut rt, " |\n");
        rt.frame(dt);
        let w_mid = table_outer(&rt).rect[2];
        let w_target = table_outer(&rt).target[2];
        assert!(w_mid > w_open + 1.0 && w_target - w_mid > 80.0, "final row spring launched: {w_open} -> {w_mid} -> {w_target}");

        // Stream ends (`streaming: true -> false`) on the very next SSE event while the spring is in flight.
        rt.update(|d, tx| {
            tx.instant();
            d.streaming = false;
        });
        rt.frame(dt);
        let w_after_end = table_outer(&rt).rect[2];
        assert!(
            w_after_end > w_mid && w_target - w_after_end > 50.0,
            "ending stream mid-flight must preserve active outer+column springs instead of snapping: mid={w_mid} after={w_after_end} target={w_target}"
        );
        for _ in 0..120 {
            rt.frame(dt);
        }
        assert!((table_outer(&rt).rect[2] - w_target).abs() < 0.2);
        assert!(!rt.animating, "EOF stream-ended table must rest at 0 Hz after settling");
    }
}

#[test]
fn crossing_overflow_threshold_keeps_scroll_wrapper_paths_and_springs_unbroken() {
    let dt = 1.0 / 120.0;
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_full_width(false)
        .text_width(420.0)
        .table_scroll_bar(k.c.border_muted, k.c.border_strong);

    let mut rt = new_rt(
        StreamDoc {
            src: "| Col 0 | Col 1 | Col 2 |\n|---|---|---|\n| a | b | c |\n".to_owned(),
            style,
            width: 420.0,
            streaming: true,
            streaming_motion: true,
            scroll_wide: true,
        },
        2.0,
    );

    assert!(
        !rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("scroll-bar")),
        "under-width table must not mount scroll-bar track"
    );
    let paths_before: Vec<String> = ["scroll", "th", "tbc", "tb"]
        .into_iter()
        .map(|key| by_key(&rt, key).path)
        .chain([by_suffix(&rt, "/th/c0").path, by_suffix(&rt, "/r0/c0").path])
        .collect();

    // Start a mid-width glide (< 420 pt), advance 2 frames so springs are in flight.
    push_chunk(&mut rt, "| medium_alpha_token | medium_beta_token | c |\n");
    rt.frame(dt);
    rt.frame(dt);
    let decor_mid = table_outer(&rt).rect[2];
    let th_mid = by_key(&rt, "th").rect[2];
    assert!(decor_mid < 360.0, "still under 420pt before overflow row: {decor_mid}");

    // Now finish an overflowing row (> 540 pt total minimum width) so `over` flips `false -> true`.
    push_chunk(
        &mut rt,
        "| Pneumonoultramicroscopic_alpha | Pneumonoultramicroscopic_beta | Pneumonoultramicroscopic_gamma |\n",
    );
    rt.frame(dt);

    assert!(
        rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("scroll-bar")),
        "overflowing table mounts overlay scroll-bar"
    );
    let paths_after: Vec<String> = ["scroll", "th", "tbc", "tb"]
        .into_iter()
        .map(|key| by_key(&rt, key).path)
        .chain([by_suffix(&rt, "/th/c0").path, by_suffix(&rt, "/r0/c0").path])
        .collect();
    assert_eq!(
        paths_before, paths_after,
        "crossing over: false -> true must preserve every descendant key path"
    );

    let decor_cross = table_outer(&rt).rect[2];
    let th_cross = by_key(&rt, "th").rect[2];
    let th_target = by_key(&rt, "th").target[2];
    assert!(th_target > 500.0, "inner rows overflow 420pt viewport: {th_target}");
    assert!(
        decor_cross > decor_mid && decor_cross < 405.0,
        "outer decor must continue gliding smoothly toward 420pt instead of snapping on overflow: mid={decor_mid} cross={decor_cross}"
    );
    assert!(
        th_cross > th_mid && th_cross < th_target - 80.0,
        "inner row width must continue gliding smoothly instead of snapping when ScrollBar mounts: mid={th_mid} cross={th_cross} target={th_target}"
    );

    for _ in 0..120 {
        rt.frame(dt);
    }
    assert!((table_outer(&rt).rect[2] - 420.0).abs() < 0.2, "decor settled at 420pt column cap");
    assert!((by_key(&rt, "th").rect[2] - th_target).abs() < 0.2, "inner rows settled at overflowing width");
    assert!(!rt.animating, "overflowing table must rest at 0 Hz after settling");
}

#[test]
fn center_and_right_aligned_columns_glide_without_clipping_or_detachment() {
    let dt = 1.0 / 120.0;
    let mut rt = new_rt(
        StreamDoc {
            src: "| Metric | State | Count |\n|:---|:---:|---:|\n| hits | ok | 42 |\n".to_owned(),
            style: MarkdownStyle::neutral(true),
            width: 680.0,
            streaming: true,
            streaming_motion: true,
            scroll_wide: true,
        },
        1.0,
    );
    push_chunk(&mut rt, "| total | steady_centered_column_expansion | 1,234,567,890,123,456 |\n");
    for step in 0..120 {
        rt.frame(dt);

        // Center-aligned column (`:---:`): 'ok' stays centered inside animated cell bounds.
        let r0_c1 = by_suffix(&rt, "/r0/c1").rect;
        let (mid_l, mid_r) = cell_ink_bounds(&rt, r0_c1, 1.0, "centered 'ok'");
        let ink_center = (mid_l + mid_r) * 0.5;
        let cell_center = r0_c1[0] + r0_c1[2] * 0.5;
        assert!(
            (ink_center - cell_center).abs() < 2.5,
            "step {step}: centered ink ({ink_center}) drifted from animated cell center ({cell_center}) in {r0_c1:?}"
        );

        // Right-aligned column (`---:`): '42' rides the cell's animated trailing edge.
        let r0_c2 = by_suffix(&rt, "/r0/c2").rect;
        let (_, ink_right) = cell_ink_bounds(&rt, r0_c2, 1.0, "right-aligned '42'");
        let right_edge = r0_c2[0] + r0_c2[2];
        assert!(
            (ink_right - (right_edge - 10.0)).abs() < 2.5,
            "step {step}: right-aligned ink ({ink_right}) detached from animated cell right padding ({}) in {r0_c2:?}",
            right_edge - 10.0
        );
    }
    assert!(!rt.animating, "aligned table must rest at 0 Hz after settling");
}

#[test]
fn rtl_ruled_columns_glide_without_rule_or_glyph_detachment() {
    let dt = 1.0 / 120.0;
    let rule_c = Color { r: 0.3, g: 0.5, b: 0.9, a: 1.0 };
    let mut rt = new_rt(
        StreamDoc {
            src: "| الاسم | القيمة |\n|---|---|\n| أول | ١٠ |\n".to_owned(),
            style: MarkdownStyle::neutral(true).table_column_rules(Some(rule_c)),
            width: 680.0,
            streaming: true,
            streaming_motion: true,
            scroll_wide: true,
        },
        1.0,
    );
    push_chunk(&mut rt, "| ثاني | قيمة عربية طويلة جدا لتوسيع العمود الثاني بسلاسة |\n");
    for step in 0..120 {
        rt.frame(dt);
        let th_c1 = by_suffix(&rt, "/th/c1").rect;
        let rule = by_suffix(&rt, "/th/c1/rule").rect;
        assert!(
            ((rule[0] + rule[2]) - (th_c1[0] + th_c1[2])).abs() < 0.2,
            "step {step}: RTL column rule {rule:?} detached from cell right edge {th_c1:?}"
        );
        let (_, th_ink_right) = cell_ink_bounds(&rt, th_c1, 1.0, "RTL header 'القيمة'");
        assert!(
            (th_ink_right - (th_c1[0] + th_c1[2] - 10.0)).abs() < 2.5,
            "step {step}: RTL header ink ({th_ink_right}) detached from animated cell right padding ({}) in {th_c1:?}",
            th_c1[0] + th_c1[2] - 10.0
        );
        let r0_c1 = by_suffix(&rt, "/r0/c1").rect;
        let (_, r0_ink_right) = cell_ink_bounds(&rt, r0_c1, 1.0, "RTL cell '١٠'");
        assert!(
            (r0_ink_right - (r0_c1[0] + r0_c1[2] - 10.0)).abs() < 2.5,
            "step {step}: RTL ink ({r0_ink_right}) detached from animated cell right padding ({}) in {r0_c1:?}",
            r0_c1[0] + r0_c1[2] - 10.0
        );
    }
    assert!(!rt.animating, "RTL table must rest at 0 Hz after settling");
}

#[test]
fn aligned_and_rtl_cell_ink_keeps_gliding_when_streaming_ends_mid_flight() {
    let dt = 1.0 / 120.0;

    // 1. Centered and right-aligned glyphs, including inline code, keep following
    //    the moving cell bounds when streaming ends mid-spring.
    {
        let mut rt = new_rt(
            StreamDoc {
                src: "| Metric | State | Count |\n|:---|:---:|---:|\n| code | `ok` | `42` |\n| raw | ok | 7 |\n| rtl | تم | ألف |\n".to_owned(),
                style: MarkdownStyle::neutral(true),
                width: 680.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: true,
            },
            1.0,
        );
        let right_paths = ["/r0/c2", "/r1/c2", "/r2/c2"];
        let right_pads: Vec<f32> = right_paths
            .iter()
            .map(|s| {
                let c = by_suffix(&rt, s).rect;
                (c[0] + c[2]) - cell_ink_bounds(&rt, c, 1.0, s).1
            })
            .collect();

        push_chunk(&mut rt, "| total | steady_centered_column_expansion | 1,234,567,890,123,456 |\n");
        rt.frame(dt);
        rt.frame(dt);
        let c2_mid = by_suffix(&rt, "/r0/c2");
        assert!(c2_mid.target[2] - c2_mid.rect[2] > 60.0, "spring is mid-flight before stream end: {c2_mid:?}");

        rt.update(|d, tx| {
            tx.instant();
            d.streaming = false;
        });

        let mut prev_code_right = cell_ink_bounds(&rt, c2_mid.rect, 1.0, "mid `42`").1;
        for step in 0..120 {
            rt.frame(dt);
            for suffix in ["/r0/c1", "/r1/c1", "/r2/c1"] {
                let c1 = by_suffix(&rt, suffix).rect;
                let (l, r) = cell_ink_bounds(&rt, c1, 1.0, suffix);
                assert!(
                    ((l + r) * 0.5 - (c1[0] + c1[2] * 0.5)).abs() < 2.5,
                    "step {step} ({suffix}): centered ink drifted after streaming=false in {c1:?}"
                );
            }
            for (idx, (suffix, &want_pad)) in right_paths.iter().zip(&right_pads).enumerate() {
                let c2 = by_suffix(&rt, suffix).rect;
                let (_, ink_right) = cell_ink_bounds(&rt, c2, 1.0, suffix);
                assert!(
                    (((c2[0] + c2[2]) - ink_right) - want_pad).abs() < 2.0,
                    "step {step} ({suffix}): right-aligned ink detached after streaming=false (right={ink_right} cell={c2:?})"
                );
                if idx == 0 {
                    assert!(ink_right + 0.25 >= prev_code_right, "step {step}: `42` ink reversed ({prev_code_right} -> {ink_right})");
                    prev_code_right = ink_right;
                }
            }
        }
        assert!(!rt.animating, "post-stream aligned table must rest at 0 Hz");
    }

    // 2. RTL table (including an LTR path cell aligned to the Arabic column's right edge AND an
    //    RTL cell inside an LTR right-aligned column) when `streaming` flips `true -> false` mid-flight.
    {
        let mut rt = new_rt(
            StreamDoc {
                src: "| المسار | القيمة |\n|---|---|\n| src/lib.rs | ١٠ |\n".to_owned(),
                style: MarkdownStyle::neutral(true),
                width: 680.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: true,
            },
            1.0,
        );
        // The Arabic digit's side bearing varies with the platform font.
        // Compare each moving edge with the same stationary label.
        let paths = ["/th/c1", "/r0/c1", "/r0/c0"];
        let pads = paths.map(|s| {
            let c = by_suffix(&rt, s).rect;
            c[0] + c[2] - cell_ink_bounds(&rt, c, 1.0, s).1
        });
        push_chunk(&mut rt, "| crates/rune-kit/src/markdown/table/measure.rs | قيمة عربية طويلة جدا لتوسيع العمود الثاني |\n");
        rt.frame(dt);
        rt.frame(dt);
        assert!(by_suffix(&rt, "/r0/c1").target[2] - by_suffix(&rt, "/r0/c1").rect[2] > 60.0);

        rt.update(|d, tx| {
            tx.instant();
            d.streaming = false;
        });
        for step in 0..120 {
            rt.frame(dt);
            for (suffix, pad) in paths.into_iter().zip(pads) {
                let c = by_suffix(&rt, suffix).rect;
                let (_, ink_r) = cell_ink_bounds(&rt, c, 1.0, suffix);
                assert!(
                    (ink_r - (c[0] + c[2] - pad)).abs() < 2.0,
                    "step {step} ({suffix}): RTL-table ink ({ink_r}) detached after streaming=false in {c:?}, rest inset {pad}"
                );
            }
        }
        assert!(!rt.animating, "post-stream RTL table must rest at 0 Hz");
    }
}

#[test]
fn shrinking_aligned_columns_in_full_width_table_card_glide_widest_and_inline_code_cells() {
    let dt = 1.0 / 120.0;
    let scale = 2.0;
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .text_width(640.0)
        .link_icons(14.0, 4.0);

    let mut rt = new_rt(
        StreamDoc {
            src: concat!(
                "| Summary | State | Code | Count |\n",
                "|:---|:---:|---:|---:|\n",
                "| boot | `ready_ok` | `12,345` | 987,654 |\n",
                "| warm | ok | `42` | 7 |\n",
            )
            .to_owned(),
            style: style.clone(),
            width: 640.0,
            streaming: true,
            streaming_motion: true,
            scroll_wide: true,
        },
        scale,
    );

    // Initially total natural width < 640 pt, so `table_full_width(true)` expands all 4 columns.
    // Record each right-aligned cell's exact trailing margin (covering plain widest `987,654`,
    // inline-code widest `` `12,345` ``, inline-code `` `42` ``, and headers).
    let c1_w0 = by_suffix(&rt, "/r0/c1").rect[2];
    let c2_w0 = by_suffix(&rt, "/r0/c2").rect[2];
    let c3_w0 = by_suffix(&rt, "/r0/c3").rect[2];
    let right_cells = ["/th/c2", "/r0/c2", "/r1/c2", "/th/c3", "/r0/c3", "/r1/c3"];
    let rest_margins: Vec<f32> = right_cells
        .iter()
        .map(|s| {
            let c = by_suffix(&rt, s).rect;
            (c[0] + c[2]) - cell_ink_bounds(&rt, c, scale, s).1
        })
        .collect();

    // Appending a wide prose cell in Col 0 shrinks Columns 1, 2, and 3 toward their content widths.
    push_chunk(
        &mut rt,
        "| A detailed multi-word streaming explanation that claims most of the full-width card budget | ok | `42` | 7 |\n",
    );
    rt.frame(dt);
    let c1_target = by_suffix(&rt, "/r0/c1").target[2];
    let c2_target = by_suffix(&rt, "/r0/c2").target[2];
    let c3_target = by_suffix(&rt, "/r0/c3").target[2];
    assert!(
        c1_target < c1_w0 - 35.0 && c2_target < c2_w0 - 35.0 && c3_target < c3_w0 - 35.0,
        "aligned columns shrunk substantially: c1 {c1_w0}->{c1_target}, c2 {c2_w0}->{c2_target}, c3 {c3_w0}->{c3_target}"
    );

    for step in 0..120 {
        if step == 0 {
            let w2 = by_suffix(&rt, "/r0/c2").rect[2];
            assert!(w2 < c2_w0 - 0.5 && w2 > c2_target + 15.0, "shrinking column glides smoothly on frame 1: {w2}");
        }
        for suffix in ["/th/c1", "/r0/c1", "/r1/c1"] {
            let c1 = by_suffix(&rt, suffix).rect;
            let (l, r) = cell_ink_bounds(&rt, c1, scale, suffix);
            assert!(
                ((l + r) * 0.5 - (c1[0] + c1[2] * 0.5)).abs() < 2.5,
                "step {step} ({suffix}): centered ink drifted during column shrink in {c1:?}"
            );
        }
        for (suffix, &want_margin) in right_cells.iter().zip(&rest_margins) {
            let c = by_suffix(&rt, suffix).rect;
            let (_, ink_r) = cell_ink_bounds(&rt, c, scale, suffix);
            let margin = (c[0] + c[2]) - ink_r;
            assert!(
                (margin - want_margin).abs() < 2.0,
                "step {step} ({suffix}): right-aligned ink snapped/detached during shrink (margin={margin} want={want_margin} cell={c:?})"
            );
        }
        rt.frame(dt);
    }
    assert!(!rt.animating, "shrunk table_card must rest at 0 Hz after settling");

    // Right-aligned links wrap with their icons and pills when the column shrinks.
    let pill_src = concat!(
        "| Summary | Links |\n",
        "|:---|---:|\n",
        "| Pneumonoultramicroscopic_column_zero_forcing_wrap | Visit [docs](https://example.com/a) and [chip](https://example.com/pill) |\n",
    );
    let mut pill_rt = Runtime::new(
        (pill_src, style),
        |(doc, st): &(&'static str, MarkdownStyle), _: &mut Cx<(&'static str, MarkdownStyle)>| {
            col().w(360.0).child(
                Markdown::new(*doc)
                    .scroll_wide(true)
                    .link_pill(|url| url.ends_with("/pill").then(|| (PillStyle::new(), None)))
                    .render(&st.clone().text_width(360.0)),
            )
        },
        (400.0, 400.0),
        Env::new(true, scale),
    );
    pill_rt.frame(0.0);
    let (th, tb, tbc) = (by_key(&pill_rt, "th").rect, by_key(&pill_rt, "tb").rect, by_key(&pill_rt, "tbc").rect);
    assert!(tbc[3] > 40.0, "icon + pill cell in shrunk right-aligned column must wrap onto >= 2 lines: {tbc:?}");
    assert!((tb[1] - (th[1] + th[3])).abs() < 1e-3 && (tb[3] - tbc[3]).abs() < 1e-3, "header/body card seam stayed exact");
}

#[test]
fn reduced_motion_streaming_motion_off_and_settled_tables_snap_with_zero_wasted_frames() {
    let dt = 1.0 / 120.0;
    let narrow = "| Col A | Col B |\n|---|---|\n| a | b |\n";
    let wide_row = "| very_wide_settled_column_value_alpha_beta | second_column_value |\n";

    let assert_all_landed = |rt: &Runtime<StreamDoc>, label: &str| {
        for e in rt.elements().into_iter().filter(|e| !e.exiting) {
            for axis in 0..4 {
                assert!(
                    (e.rect[axis] - e.target[axis]).abs() < 1e-2,
                    "{label}: element {:?} ({}) rect {:?} != target {:?}",
                    e.key,
                    e.path,
                    e.rect,
                    e.target
                );
            }
        }
    };

    // 1. Non-streaming settled table (`streaming = false`): zero animation on mount and zero
    //    animation on in-place content replacement inside a growth stack.
    {
        let mut rt = new_rt(
            StreamDoc {
                src: narrow.to_owned(),
                style: MarkdownStyle::neutral(true),
                width: 680.0,
                streaming: false,
                streaming_motion: true,
                scroll_wide: false,
            },
            1.0,
        );
        assert!(!rt.animating, "settled table mount must not animate");
        assert_all_landed(&rt, "settled mount");

        rt.update(|d, _| {
            d.src = "| Col A | Col B |\n|---|---|\n| very_wide_settled_column_value_alpha_beta | b |\n".to_owned();
        });
        let anim = rt.frame(dt);
        assert!(!anim && !rt.animating, "non-streaming table widen must snap with zero wasted frames");
        assert_all_landed(&rt, "settled widen");

        push_chunk(&mut rt, wide_row);
        let anim = rt.frame(dt);
        assert!(!anim && !rt.animating, "non-streaming table row append must snap with zero wasted frames");
        assert_all_landed(&rt, "settled append");

        // Even without a trailing newline (`t.open == true` in parser), a non-streaming table must snap immediately.
        rt.update(|d, _| {
            d.src = "| Col A | Col B |\n|---|---|\n| a | b |\n| even_wider_unterminated_static_table_row_alpha_beta_gamma | second_column_value |".to_owned();
        });
        let anim = rt.frame(dt);
        assert!(!anim && !rt.animating, "unterminated non-streaming table widen must snap immediately");
        assert_all_landed(&rt, "settled unterminated widen");
    }

    // 2. `streaming(true).streaming_motion(false)`: zero animation across widening and close.
    {
        let mut rt = new_rt(
            StreamDoc {
                src: narrow.to_owned(),
                style: MarkdownStyle::neutral(true),
                width: 680.0,
                streaming: true,
                streaming_motion: false,
                scroll_wide: false,
            },
            1.0,
        );
        push_chunk(&mut rt, wide_row);
        let anim = rt.frame(dt);
        assert!(!anim && !rt.animating, "streaming_motion(false) must snap immediately");
        assert_all_landed(&rt, "streaming_motion(false)");
    }

    // 3. System Reduce Motion (`set_system_reduced_motion(true)`): horizontal layout snaps on frame 1.
    {
        let mut rt = new_rt(
            StreamDoc {
                src: narrow.to_owned(),
                style: MarkdownStyle::neutral(true),
                width: 680.0,
                streaming: true,
                streaming_motion: true,
                scroll_wide: false,
            },
            1.0,
        );
        rt.set_system_reduced_motion(true);
        push_chunk(&mut rt, wide_row);
        let anim = rt.frame(dt);
        assert!(!anim && !rt.animating, "Reduce Motion must snap with zero wasted frames");
        assert_all_landed(&rt, "reduced motion");
    }
}

#[test]
fn streaming_table_passes_motion_gate_at_120hz() {
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_full_width(false)
        .text_width(460.0)
        .table_scroll_bar(k.c.border_muted, k.c.border_strong);

    let rt = Runtime::new(
        StreamDoc {
            src: "| File | Status |\n|---|---|\n| mod.rs | ok |\n".to_owned(),
            style,
            width: 460.0,
            streaming: true,
            streaming_motion: true,
            scroll_wide: true,
        },
        stream_view,
        (500.0, 640.0),
        Env::new(true, 2.0),
    );

    let mut run = rune::motion_gate::Run::new(rt, 120.0);
    run.idle(0.1);
    run.step();

    let chunks = [
        "| crates/rune-kit/src/markdown",
        "/table.rs | smooth",
        " |\n",
        "| crates/rune-kit/src/markdown/table/measure_and_column_solver_overflowing_identifier.rs | ",
        "scrolling_smoothly_across_overflow_threshold",
        " |\n\n",
        "Done.\n",
    ];
    for chunk in chunks {
        push_chunk(&mut run.rt, chunk);
        run.play(0.08);
    }
    run.rt.state.streaming = false;
    run.rt.invalidate();
    run.play(0.8);
    assert!(!run.rt.animating, "motion_gate scenario must rest at 0 Hz after settling");

    let findings = rune::motion_gate::check(&run.rec);
    let bad: Vec<_> = findings
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                "jump"
                    | "step-snap"
                    | "jerk"
                    | "reversal"
                    | "overshoot"
                    | "jiggle"
                    | "pixel-jitter"
                    | "remount"
                    | "appear-then-jump"
                    | "never-settles"
            )
        })
        .collect();
    assert!(bad.is_empty(), "streaming table triggered motion_gate findings: {bad:#?}");
}
#[test]
fn finishing_a_wide_cell_rewraps_at_the_moving_boundary() {
    check_wrapped_cell(false);
    check_wrapped_cell(true);
}

fn check_wrapped_cell(scroll_wide: bool) {
    let mut rt = new_rt(StreamDoc {
        src: "| Key | Value |\n|---|---|\n| a | short |\n| b | one two three four five six seven eight nine ten".into(),
        style: MarkdownStyle::neutral(true).text_width(580.0).table_full_width(false),
        width: 580.0,
        streaming: true,
        streaming_motion: true,
        scroll_wide,
    }, 1.0);
    let cell = |rt: &Runtime<StreamDoc>| by_suffix(rt, "/r1/c1");
    let rows = |rt: &Runtime<StreamDoc>| {
        let [x, y, w, h] = cell(rt).rect;
        let mut lines = Vec::<f32>::new();
        for glyph in rt.instances.iter().filter(|g| g.params[1] == rune::render::KIND_GLYPH) {
            let [gx, gy, _, gh] = glyph.rect;
            if gx >= x && gx < x + w && gy >= y && gy + gh <= y + h
                && !lines.iter().any(|&top| (top - gy).abs() < 8.0)
            {
                lines.push(gy);
            }
        }
        lines.len()
    };
    let old = cell(&rt).rect;
    assert!(rows(&rt) >= 3, "fixture must wrap: {old:?}");
    push_chunk(&mut rt, " |\n");
    rt.frame(1.0 / 120.0);
    let first = cell(&rt);
    assert!(first.target[2] > old[2] + 100.0 && first.target[3] < old[3] - 20.0);
    assert!(first.rect[3] > old[3] - 10.0, "clip jumped: {old:?} -> {:?}", first.rect);
    assert!(first.visible[3] > old[3] - 10.0 && rows(&rt) >= 3, "lost wrapped ink: {:?}", first.visible);
    for _ in 0..100 { rt.frame(1.0 / 120.0); }
    assert_eq!(rows(&rt), 1);
    assert!((cell(&rt).rect[3] - first.target[3]).abs() < 0.1);
}

#[test]
fn closing_a_cell_and_ending_the_stream_keeps_its_word_fade() {
    fn view(s: &(String, bool), _: &mut Cx<(String, bool)>) -> El {
        col().w(580.0).child(Markdown::new(s.0.as_str()).streaming(s.1)
            .streaming_motion(true).reveal(0.25).render(&MarkdownStyle::neutral(true)))
    }
    let src = "| Key | Value |\n|---|---|\n| a | short |\n| b | one";
    let mut rt = Runtime::new((src.to_owned(), true), view, (600.0, 640.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| s.0.push_str(" two three four five six seven eight nine"));
    rt.frame(0.01);
    let cell = |rt: &Runtime<(String, bool)>| by_suffix(rt, "/r1/c1/#0");
    let before = cell(&rt);
    assert!(before.revealing);
    rt.update(|s, tx| { s.0.push_str(" |\n"); tx.instant(); });
    rt.frame(0.01);
    assert!(cell(&rt).revealing && cell(&rt).rect[2] < cell(&rt).target[2]);
    rt.update(|s, tx| { s.1 = false; tx.instant(); });
    rt.frame(0.01);
    assert!(cell(&rt).revealing && cell(&rt).path == before.path);
    for _ in 0..120 { rt.frame(0.01); }
    assert!(!cell(&rt).revealing && !rt.animating);
}
