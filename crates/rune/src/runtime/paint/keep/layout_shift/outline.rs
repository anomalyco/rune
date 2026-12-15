//! Gliding Windfoil outline-glyph horizontal rebase and per-glyph IEEE-754 quantization-bin
//! invariance checks for `PaintKeep` layout-shift reuse.

use super::*;

/// Bitmask for `Ink(u32)` horizontal monospace-cell centering shift (`rune-text::mono_cells`).
const MONO_SHIFT_MASK: u32 = 0x7FE0_0000;

/// True when `a` and `b` share sign and IEEE-754 binary exponent (same power-of-two binade),
/// so adding an exact integer `d_int` shifts only integer mantissa bits with zero fractional drift.
#[inline(always)]
fn same_f32_binade(a: f32, b: f32) -> bool {
    a != 0.0
        && b != 0.0
        && a.is_sign_positive() == b.is_sign_positive()
        && ((a.to_bits() >> 23) & 0xff) == ((b.to_bits() >> 23) & 0xff)
}

/// Verifies that every glyph pen `at_x` emitted by `laid` at `prev_rest` vs `cur_rest = prev_rest + d_int`
/// lands in the exact same 1/256-pixel quantization bin (preventing IEEE-754 binade-crossing
/// tie flips such as `125.123039 -> 129.123047` jumping from phase `0` to `0.25`).
fn outline_glyph_bins_invariant(
    n: &Node,
    laid: &crate::text::TextLayout,
    prev_rest: f32,
    cur_rest: f32,
    d_int: f32,
) -> bool {
    if d_int == 0.0 {
        return true;
    }
    if n.run_layout.is_some()
        || n.cold.get().and_then(|c| c.tabular_layout.as_deref()).is_some()
    {
        return false;
    }
    let flow = laid.view();
    let w = flow.full_width();
    if !matches!(laid, crate::text::TextLayout::Columns(_))
        && same_f32_binade(prev_rest, cur_rest)
        && same_f32_binade(prev_rest, prev_rest + w)
        && same_f32_binade(cur_rest, cur_rest + w)
    {
        return true;
    }
    let d256 = d_int * 256.0;
    for piece in flow.pieces_in(f32::NEG_INFINITY, f32::INFINITY) {
        let (p_prev, p_cur) = (prev_rest + piece.x, cur_rest + piece.x);
        if (p_prev + d_int).to_bits() != p_cur.to_bits() {
            return false;
        }
        for li in piece.line_range() {
            let Some(line) = piece.layout.get(li) else { break };
            for item in line.items() {
                let parley::PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let run_lo_p = p_prev + gr.offset() - 2.0;
                let run_hi_p = p_prev + gr.offset() + gr.advance() + 2.0;
                let run_lo_c = p_cur + gr.offset() - 2.0;
                let run_hi_c = p_cur + gr.offset() + gr.advance() + 2.0;
                if same_f32_binade(run_lo_p, run_lo_c)
                    && same_f32_binade(run_lo_p, run_hi_p)
                    && same_f32_binade(run_lo_c, run_hi_c)
                {
                    continue;
                }
                if (gr.style().brush.0 & MONO_SHIFT_MASK) != 0 {
                    return false;
                }
                let mut rel = gr.offset();
                for g in gr.glyphs() {
                    let at_prev = (p_prev + rel) + g.x;
                    let at_cur = (p_cur + rel) + g.x;
                    if !same_f32_binade(at_prev, at_cur)
                        && (at_prev * 256.0).round() + d256 != (at_cur * 256.0).round()
                    {
                        return false;
                    }
                    rel += g.advance;
                }
            }
        }
    }
    true
}

/// Validates gliding Windfoil outline-text horizontal rebase for text node `n`, returning
/// `Some((prev_ox, cur_ox, d_int))` only when every outline glyph's quantization bin is provably
/// invariant under the integer rest shift `d_int`.
pub(super) fn validate_outline_text_x(
    rt: &RuntimeCore,
    n: &Node,
    spec: &crate::el::TextSpec,
    pv: &pixel_snap::KeptXGlidePreview,
    cur_ox: f32,
    s: f32,
) -> Option<(f32, f32, f32)> {
    let prev_ox = pv.prev_out_x[0] - pv.prev_out_x[0].round();
    let d_int = pv.out_x[0].round() - pv.prev_out_x[0].round();
    if !rt.text.draws_outline_glides()
        || n.input.is_some()
        || cur_ox.abs() < 1.0 / 256.0
        || prev_ox.abs() < 1.0 / 256.0
        || !d_int.is_finite()
    {
        return None;
    }
    let laid = n.text_layout()?;
    let flow = laid.view();
    let raw_ins = rt.tree.tables.node_inset(n);
    let (ins0, ins2) = (raw_ins[0] * s, raw_ins[2] * s);
    let tw = crate::runtime::text_width(flow.full_width());
    let prev_rest = crate::runtime::commit::text_layout::text_x_flow(
        spec,
        pv.prev_out_x[0] + pv.exact_off_x + ins0,
        pv.prev_out_x[1] + pv.exact_off_x - ins2,
        tw,
        flow,
        1.0,
    ) - prev_ox;
    let cur_rest = crate::runtime::commit::text_layout::text_x_flow(
        spec,
        pv.out_x[0] + pv.exact_off_x + ins0,
        pv.out_x[1] + pv.exact_off_x - ins2,
        tw,
        flow,
        1.0,
    ) - cur_ox;
    if (prev_rest + d_int).to_bits() != cur_rest.to_bits()
        || !outline_glyph_bins_invariant(n, laid, prev_rest, cur_rest, d_int)
    {
        return None;
    }
    Some((prev_ox, cur_ox, d_int))
}

/// Rebases a copied unscaled Windfoil outline glyph (`KIND_GLYPH && radii[3] == 1.0`) from
/// `(prev_ox, cur_ox, d_int)` to match `push_outline` bit-for-bit across both quarter-pixel and
/// 1/60-pixel CoreText subpixel quantization.
#[inline]
pub(in crate::runtime::paint::keep) fn rebase_outline_glyph_x(
    q: &mut Instance,
    src: &Instance,
    prev_ox: f32,
    cur_ox: f32,
    d_int: f32,
) {
    if src.params[1] == crate::render::KIND_GLYPH && src.radii[3] == 1.0 {
        let raw_pen = src.radii[0] - prev_ox;
        let mut pen_i = raw_pen.floor();
        let mut subpx = ((raw_pen - pen_i) * 60.0).round();
        if subpx >= 60.0 {
            pen_i += 1.0;
            subpx = 0.0;
        }
        q.radii[0] = ((pen_i + d_int) + subpx / 60.0) + cur_ox;
        q.rect[0] = ((src.rect[0] - prev_ox).round() + d_int) + cur_ox;
    }
}
