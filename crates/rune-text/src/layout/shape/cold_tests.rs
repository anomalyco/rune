//! Bit-exact parity tests for the plain-ASCII single-line cold-shaping fast path.

use super::ascii::take_plain_ascii_fast_hits;
use crate::{Color, GlyphQuad, Ink, Layout, Span, TextStyle, TextSystem};

#[derive(Debug, PartialEq, Eq)]
struct LayoutSig {
    lines: usize,
    width: u32,
    full_width: u32,
    height: u32,
    rtl: bool,
    line_metrics: Vec<(usize, usize, u32, u32, u32, u32, u32, u32)>,
    runs: Vec<(u64, u32, u32, usize, usize, bool)>,
    clusters: Vec<(usize, usize, u32, bool, bool)>,
    glyphs: Vec<(u32, u32, u32, u32)>,
}

fn layout_sig(layout: &Layout<Ink>) -> LayoutSig {
    let mut line_metrics = Vec::new();
    let mut runs = Vec::new();
    let mut clusters = Vec::new();
    let mut glyphs = Vec::new();
    for line in layout.lines() {
        let m = line.metrics();
        let tr = line.text_range();
        line_metrics.push((
            tr.start,
            tr.end,
            m.baseline.to_bits(),
            m.advance.to_bits(),
            m.offset.to_bits(),
            m.inline_min_coord.to_bits(),
            m.block_min_coord.to_bits(),
            m.block_max_coord.to_bits(),
        ));
        for run in line.runs() {
            let f = run.font();
            let rtr = run.text_range();
            runs.push((
                f.data.id(),
                f.index,
                run.font_size().to_bits(),
                rtr.start,
                rtr.end,
                run.is_rtl(),
            ));
            for cl in run.visual_clusters() {
                let ctr = cl.text_range();
                clusters.push((
                    ctr.start,
                    ctr.end,
                    cl.advance().to_bits(),
                    cl.is_word_boundary(),
                    cl.is_rtl(),
                ));
                for g in cl.glyphs() {
                    glyphs.push((g.id, g.x.to_bits(), g.y.to_bits(), g.advance.to_bits()));
                }
            }
        }
    }
    LayoutSig {
        lines: layout.len(),
        width: layout.width().to_bits(),
        full_width: layout.full_width().to_bits(),
        height: layout.height().to_bits(),
        rtl: layout.is_rtl(),
        line_metrics,
        runs,
        clusters,
        glyphs,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct QuadSig {
    rect: [u32; 4],
    uv: [u32; 2],
    ink: u32,
    byte: u32,
    color: u32,
    outline: Option<([u32; 2], u32, u32, u32, u32, u32, u32)>,
    lcd: bool,
}

fn quad_sig(quads: &[GlyphQuad]) -> Vec<QuadSig> {
    quads
        .iter()
        .map(|q| {
            let GlyphQuad {
                rect,
                uv,
                ink,
                byte,
                color,
                outline,
                lcd,
            } = *q;
            QuadSig {
                rect: rect.map(f32::to_bits),
                uv: uv.map(f32::to_bits),
                ink,
                byte,
                color,
                outline: outline.map(|o| {
                    (
                        o.pen.map(f32::to_bits),
                        o.scale.to_bits(),
                        o.zoom.to_bits(),
                        o.record,
                        o.hint,
                        o.radius.to_bits(),
                        o.coverage,
                    )
                }),
                lcd,
            }
        })
        .collect()
}

#[test]
fn plain_ascii_single_line_fast_path_matches_full_path_bit_for_bit() {
    let cases: &[(&str, TextStyle, f32, Option<f32>)] = &[
        (
            "Row 12345 - Active status",
            TextStyle::new(14.0, 400.0),
            1.0,
            None,
        ),
        (
            "Bold italic tracked label!",
            TextStyle::new(15.0, 700.0).italic().tracking(0.5),
            2.0,
            None,
        ),
        (
            "fn main() -> usize { 42 }",
            TextStyle::new(13.0, 400.0).mono(),
            1.0,
            None,
        ),
        (
            "Constrained ASCII wrapping across words in a narrow column",
            TextStyle::new(14.0, 400.0),
            1.0,
            Some(120.0),
        ),
    ];

    let all = f32::NEG_INFINITY..f32::INFINITY;
    for &(sample, style, scale, max_width) in cases {
        let mut ts_fast = TextSystem::default();
        let mut ts_full = TextSystem::default();
        ts_fast.set_glyph_inks(Color::WHITE, &[]);
        ts_full.set_glyph_inks(Color::WHITE, &[]);

        take_plain_ascii_fast_hits();
        let l_fast = ts_fast.layout_rich(sample, &[], style, scale, max_width);
        let fast_hits = take_plain_ascii_fast_hits();
        if !(cfg!(target_os = "windows") && style.family == crate::Family::Mono) {
            assert_eq!(
                fast_hits, 1,
                "plain ASCII case {sample:?} must take try_layout_plain_ascii",
            );
        }

        // A default no-op Span covering the text bypasses the plain-ASCII fast path while
        // producing identical styling through the full rich shaping pipeline.
        let noop_span = [Span::new(0, sample.len())];
        let l_full = ts_full.layout_rich(sample, &noop_span, style, scale, max_width);
        assert_eq!(
            take_plain_ascii_fast_hits(),
            0,
            "span-bearing control must run the full rich path",
        );

        assert_eq!(
            layout_sig(&l_fast),
            layout_sig(&l_full),
            "plain-ASCII fast path must match full rich path bit-for-bit for {sample:?}",
        );

        let mut q_fast = Vec::new();
        let mut q_full = Vec::new();
        ts_fast.glyphs_in_band(&l_fast, [0.0, 0.0], 1.0, false, all.clone(), &mut q_fast);
        ts_full.glyphs_in_band(&l_full, [0.0, 0.0], 1.0, false, all.clone(), &mut q_full);
        assert_eq!(
            quad_sig(&q_fast),
            quad_sig(&q_full),
            "emitted GlyphQuads must match bit-for-bit for {sample:?}",
        );
    }

    // Verify an unconstrained fast-path layout preserves exact soft-wrap opportunities so a
    // subsequent narrower `try_rebreak_cached` wraps identically to the full path.
    let wrap_text = "alpha beta gamma delta epsilon zeta";
    let style = TextStyle::new(14.0, 400.0);
    let mut ts_fast = TextSystem::default();
    let mut ts_full = TextSystem::default();
    take_plain_ascii_fast_hits();
    drop(ts_fast.layout_rich(wrap_text, &[], style, 1.0, None));
    assert_eq!(take_plain_ascii_fast_hits(), 1);
    let rebroken_fast = ts_fast.layout_rich(wrap_text, &[], style, 1.0, Some(90.0));

    let noop_span = [Span::new(0, wrap_text.len())];
    drop(ts_full.layout_rich(wrap_text, &noop_span, style, 1.0, None));
    let rebroken_full = ts_full.layout_rich(wrap_text, &noop_span, style, 1.0, Some(90.0));

    assert!(
        rebroken_fast.len() > 1,
        "rebroken layout must wrap at narrow width"
    );
    assert_eq!(
        layout_sig(&rebroken_fast),
        layout_sig(&rebroken_full),
        "rebreaking a fast-path unconstrained layout must match full-path wrapping bit-for-bit",
    );
}
