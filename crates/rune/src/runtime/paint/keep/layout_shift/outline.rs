//! Gliding Windfoil outline-glyph horizontal rebase and per-glyph IEEE-754 quantization-bin
//! invariance checks for `PaintKeep` layout-shift reuse.

use super::*;

/// Bitmask for `Ink(u32)` horizontal monospace-cell centering shift (`rune-text::mono_cells`).
const MONO_SHIFT_MASK: u32 = 0x7FE0_0000;

/// Verifies that a single glyph pen `at_x = (p + rel) + gx` (matching `glyph_emit.rs:186`)
/// lands in the exact same 1/256-pixel quantization bin on `p_prev` and `p_cur` (`d256 = d_int * 256.0`).
/// Never short-circuits on matching `f32` exponents, because upstream `p_prev -> p_cur` rounding
/// across an earlier binade (e.g. `5.12304449 -> 9.12304497`, `rel = 29.0`) can still flip the
/// 1/256-pixel snap even when `at_prev` and `at_cur` share exponent `132`.
#[inline]
pub(super) fn glyph_pen_256_invariant(
    p_prev: f32,
    p_cur: f32,
    d256: f32,
    rel: f32,
    gx: f32,
) -> bool {
    let at_prev = (p_prev + rel) + gx;
    let at_cur = (p_cur + rel) + gx;
    at_prev.is_finite()
        && at_cur.is_finite()
        && (at_prev * 256.0).round() + d256 == (at_cur * 256.0).round()
}

/// Verifies that every glyph pen `at_x` emitted by `laid` at `prev_rest` vs `cur_rest = prev_rest + d_int`
/// lands in the exact same 1/256-pixel quantization bin (so both `windows::glyph_x` quarter-pixel
/// bins and `coretext_match::glyph_x` 1/60-pixel bins shift by exact integer `d_int`).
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
    let d256 = d_int * 256.0;
    if !d256.is_finite() {
        return false;
    }
    let flow = laid.view();
    for piece in flow.pieces_in(f32::NEG_INFINITY, f32::INFINITY) {
        let (p_prev, p_cur) = (prev_rest + piece.x, cur_rest + piece.x);
        if (p_prev + d_int).to_bits() != p_cur.to_bits() {
            return false;
        }
        for li in piece.line_range() {
            let Some(line) = piece.layout.get(li) else { break };
            for item in line.items() {
                let parley::PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                if (gr.style().brush.0 & MONO_SHIFT_MASK) != 0 {
                    return false;
                }
                let mut rel = gr.offset();
                for g in gr.glyphs() {
                    if !glyph_pen_256_invariant(p_prev, p_cur, d256, rel, g.x) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_same_exponent_bin_flip_counterexample_and_rebases_clean_glyphs_bit_exact() {
        // Counterexample: prev_rest=5.12304449 -> cur_rest=9.12304497 (d_int=+4.0, rel=29.0,
        // glide=0.25): at_prev=34.123043 and at_cur=38.123047 share IEEE-754 exponent 132,
        // yet windows::glyph_x flips from 34.0 (+0.25 -> 38.25 rebased) to 38.25 (+0.25 -> 38.5 fresh).
        let prev_rest = 5.123_044_5_f32;
        let d_int = 4.0_f32;
        let cur_rest = prev_rest + d_int;
        let rel = 29.0_f32;
        let at_prev = prev_rest + rel;
        let at_cur = cur_rest + rel;
        assert_eq!((at_prev.to_bits() >> 23) & 0xff, (at_cur.to_bits() >> 23) & 0xff);
        assert!(
            !glyph_pen_256_invariant(prev_rest, cur_rest, d_int * 256.0, rel, 0.0),
            "must decline reuse when upstream binade rounding flips the 1/256-px quantization bin"
        );

        // Exact integer rest shift with both quarter-pixel (Windows) and 1/60-px third (macOS) phases.
        assert!(glyph_pen_256_invariant(12.0, 16.0, d_int * 256.0, rel, 0.0));
        let prev_ox = 0.25_f32;
        let cur_ox = -0.3125_f32;
        for phase in [0.0_f32, 0.25, 20.0 / 60.0, 40.0 / 60.0, 0.75] {
            let base_x = 41.0_f32;
            let src = Instance {
                rect: [base_x + 1.0 + prev_ox, 10.0, 12.0, 14.0],
                radii: [(base_x + phase) + prev_ox, 20.0, 0.01, 1.0],
                fill: [1.0; 4],
                border: [0.0; 4],
                params: [0.0, crate::render::KIND_GLYPH, 0.0, 1.0],
                uv: [0.0; 4],
                clip: [0.0, 0.0, 200.0, 200.0],
                fade: [0; 4],
            };
            let mut dst = src;
            rebase_outline_glyph_x(&mut dst, &src, prev_ox, cur_ox, d_int);
            let exp_pen = ((base_x + d_int) + phase) + cur_ox;
            let exp_rect = ((base_x + d_int) + 1.0) + cur_ox;
            assert_eq!(dst.radii[0].to_bits(), exp_pen.to_bits());
            assert_eq!(dst.rect[0].to_bits(), exp_rect.to_bits());
        }
    }
}
