//! Pointer arrow geometry and shape rendering for [`super::Popover::arrow`].

use rune::{Align, Color, El, LineCap, Shape, Side, el};

/// Default pointer arrow height in points when [`super::Popover::arrow`] is enabled (base width
/// `2 * size`).
pub(super) const DEFAULT_ARROW_SIZE: f32 = 6.0;

#[inline]
fn f32_norm_bits(v: f32) -> u32 {
    if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

/// Reads the cross-axis window span `[origin, length]` of `key`, invalidating only when those
/// two coordinates change (so scrolling along the main axis causes zero view rebuilds).
pub(super) fn read_cross_span(key: &str, horizontal: bool) -> Option<[f32; 2]> {
    let [p, l] = rune::memo::window_layout_with(key, move |r| {
        let (pos, len) = if horizontal { (r[0], r[2]) } else { (r[1], r[3]) };
        (pos.is_finite() && len.is_finite()).then(|| [f32_norm_bits(pos), f32_norm_bits(len)])
    })??;
    Some([f32::from_bits(p), f32::from_bits(l)])
}

/// Computes `(center, half_base)` along the popover edge facing its anchor, clamped strictly
/// inside the flat span between the surface's corner radii. Returns `None` when no positive flat
/// span remains (for example a pill-rounded or zero-length edge) or `size <= 0`.
#[cfg(test)]
pub(crate) fn arrow_span(
    edge_len: f32,
    radius: f32,
    size: f32,
    align: Align,
    anchor_center_local: Option<f32>,
) -> Option<(f32, f32)> {
    arrow_span_inset(edge_len, radius, 0.0, size, align, anchor_center_local)
}

/// Computes `(center, half_base)` along the popover edge facing its anchor, clamped inside the
/// flat span between the surface's corner radii with an additional `inset` from each corner.
/// Returns `None` when no positive flat span remains (for example a pill-rounded or zero-length
/// edge) or `size <= 0`. When `inset` leaves no room for clamping, the arrow stays centred at
/// `edge_len * 0.5` with full `half_base` (capped only by half the flat span).
pub(crate) fn arrow_span_inset(
    edge_len: f32,
    radius: f32,
    inset: f32,
    size: f32,
    align: Align,
    anchor_center_local: Option<f32>,
) -> Option<(f32, f32)> {
    if !size.is_finite() || size <= 0.0 || !edge_len.is_finite() || edge_len <= 0.0 {
        return None;
    }
    let cr = radius.max(0.0).min(edge_len * 0.5);
    let flat_lo = cr;
    let flat_hi = edge_len - cr;
    let hb = size.min((flat_hi - flat_lo).max(0.0) * 0.5);
    if hb <= 0.0 {
        return None;
    }
    let ins = crate::tokens::metrics::non_neg(inset);
    let cmin = flat_lo + ins + hb;
    let cmax = flat_hi - ins - hb;
    let center = if cmin >= cmax {
        edge_len * 0.5
    } else if let Some(target) = anchor_center_local.filter(|v| v.is_finite()) {
        target.clamp(cmin, cmax)
    } else {
        match align {
            Align::Start => cmin,
            Align::Center => edge_len * 0.5,
            Align::End => cmax,
        }
    };
    Some((center, hb))
}

/// Builds the arrow [`Shape`] translated by `offset` along the cross axis (0 when the arrow
/// element is tightly sized to `2 * hb`). `base_depth` is the distance from the outer edge of the
/// arrow element to the popover-facing edge (`hb` when tightly sized, or `size` on the unmeasured
/// strip so a narrower `hb < size` triangle stays flush with the surface).
#[allow(clippy::too_many_arguments)]
fn arrow_shape(
    side: Side,
    hb: f32,
    base_depth: f32,
    pad_in: f32,
    offset: f32,
    fill: Color,
    bw: f32,
    border: Color,
) -> Shape {
    let opaque_fill = fill.a >= 1.0 - f32::EPSILON;
    let has_fill = fill.a > 0.0;
    let has_border = bw > 0.0 && border.a > 0.0;
    let half_bw = bw * 0.5;
    let tip_inset = if has_border { half_bw.min(hb * 0.5) } else { 0.0 };
    let cover_seam = opaque_fill && has_border && 2.0 * hb > bw;

    let mut shape = Shape::new();
    match side {
        // Popover sits below the anchor: arrow along top edge, pointing up.
        Side::Bottom => {
            let tip_y = base_depth - hb + tip_inset;
            if has_fill {
                shape = shape.fill(
                    vec![[offset, base_depth], [offset + hb, tip_y], [offset + 2.0 * hb, base_depth]],
                    fill,
                );
                if cover_seam {
                    shape = shape.rect([offset + half_bw, base_depth, 2.0 * hb - bw, bw], fill);
                }
            }
            if has_border {
                let base_y = if opaque_fill { base_depth + half_bw } else { base_depth };
                shape = shape.stroke_with(
                    vec![[offset, base_y], [offset + hb, tip_y], [offset + 2.0 * hb, base_y]],
                    false,
                    bw,
                    LineCap::Round,
                    border,
                );
            }
        }
        // Popover sits above the anchor: arrow along bottom edge, pointing down.
        Side::Top => {
            if has_fill {
                shape = shape.fill(
                    vec![
                        [offset, pad_in],
                        [offset + hb, pad_in + hb - tip_inset],
                        [offset + 2.0 * hb, pad_in],
                    ],
                    fill,
                );
                if cover_seam {
                    shape = shape.rect([offset + half_bw, 0.0, 2.0 * hb - bw, bw], fill);
                }
            }
            if has_border {
                let base_y = if opaque_fill { pad_in - half_bw } else { pad_in };
                shape = shape.stroke_with(
                    vec![
                        [offset, base_y],
                        [offset + hb, pad_in + hb - tip_inset],
                        [offset + 2.0 * hb, base_y],
                    ],
                    false,
                    bw,
                    LineCap::Round,
                    border,
                );
            }
        }
        // Popover sits right of the anchor: arrow along left edge, pointing left.
        Side::Right => {
            let tip_x = base_depth - hb + tip_inset;
            if has_fill {
                shape = shape.fill(
                    vec![[base_depth, offset], [tip_x, offset + hb], [base_depth, offset + 2.0 * hb]],
                    fill,
                );
                if cover_seam {
                    shape = shape.rect([base_depth, offset + half_bw, bw, 2.0 * hb - bw], fill);
                }
            }
            if has_border {
                let base_x = if opaque_fill { base_depth + half_bw } else { base_depth };
                shape = shape.stroke_with(
                    vec![[base_x, offset], [tip_x, offset + hb], [base_x, offset + 2.0 * hb]],
                    false,
                    bw,
                    LineCap::Round,
                    border,
                );
            }
        }
        // Popover sits left of the anchor: arrow along right edge, pointing right.
        Side::Left => {
            if has_fill {
                shape = shape.fill(
                    vec![
                        [pad_in, offset],
                        [pad_in + hb - tip_inset, offset + hb],
                        [pad_in, offset + 2.0 * hb],
                    ],
                    fill,
                );
                if cover_seam {
                    shape = shape.rect([0.0, offset + half_bw, bw, 2.0 * hb - bw], fill);
                }
            }
            if has_border {
                let base_x = if opaque_fill { pad_in - half_bw } else { pad_in };
                shape = shape.stroke_with(
                    vec![
                        [base_x, offset],
                        [pad_in + hb - tip_inset, offset + hb],
                        [base_x, offset + 2.0 * hb],
                    ],
                    false,
                    bw,
                    LineCap::Round,
                    border,
                );
            }
        }
    }
    shape
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_arrow_el(
    anchor_span: Option<[f32; 2]>,
    panel_key: &str,
    side: Side,
    align: Align,
    size: f32,
    inset: f32,
    radius: f32,
    fill: Color,
    border_width: f32,
    border: Color,
) -> Option<El> {
    let has_border = border_width > 0.0 && border.a > 0.0;
    if fill.a <= 0.0 && !has_border {
        return None;
    }
    let horizontal = matches!(side, Side::Top | Side::Bottom);
    let panel_span = read_cross_span(panel_key, horizontal);
    let pad_in = if fill.a >= 1.0 - f32::EPSILON && has_border { border_width } else { 0.0 };

    if let Some([panel_pos, edge_len]) = panel_span {
        let anchor_center_local = anchor_span.map(|[ap, al]| (ap + al * 0.5) - panel_pos);
        let (center, hb) = arrow_span_inset(edge_len, radius, inset, size, align, anchor_center_local)?;
        let shape = arrow_shape(side, hb, hb, pad_in, 0.0, fill, border_width, border);
        let base = el().key("arrow").unmirrored().a11y_hidden().shape(shape);
        let positioned = match side {
            Side::Bottom => base.pin(Some(center - hb), Some(-hb), None, None).size(2.0 * hb, hb + pad_in),
            Side::Top => base.pin(Some(center - hb), None, None, Some(-hb)).size(2.0 * hb, hb + pad_in),
            Side::Right => base.pin(Some(-hb), Some(center - hb), None, None).size(hb + pad_in, 2.0 * hb),
            Side::Left => base.pin(None, Some(center - hb), Some(-hb), None).size(hb + pad_in, 2.0 * hb),
        };
        return Some(positioned);
    }

    // Unmeasured initial pass (or standalone build without Runtime layout): span the facing edge
    // and place the arrow using the resolved alignment via `shape_with`.
    let strip = el().key("arrow").unmirrored().a11y_hidden().shape_with(move |[w, h], _| {
        let edge_len = if horizontal { w } else { h };
        let Some((center, hb)) = arrow_span_inset(edge_len, radius, inset, size, align, None) else {
            return Shape::new();
        };
        arrow_shape(side, hb, size, pad_in, center - hb, fill, border_width, border)
    });
    Some(match side {
        Side::Bottom => strip.pin(Some(0.0), Some(-size), Some(0.0), None).h(size + pad_in),
        Side::Top => strip.pin(Some(0.0), None, Some(0.0), Some(-size)).h(size + pad_in),
        Side::Right => strip.pin(Some(-size), Some(0.0), None, Some(0.0)).w(size + pad_in),
        Side::Left => strip.pin(None, Some(0.0), Some(-size), Some(0.0)).w(size + pad_in),
    })
}
