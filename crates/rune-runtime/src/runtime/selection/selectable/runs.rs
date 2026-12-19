//! Drawing a selection's highlight: the line boxes of the selected bytes, joined into one rect
//! per run of words flowed as separate texts.
use super::*;

/// Trims `rect`'s vertical extent against previously emitted selection/mark highlight rects
/// recorded in `sel_rects` with matching `fill` and `clip` that horizontally overlap `rect` and
/// lie on a different visual line. Prevents 1+ px double-blended seams from pixel rounding, chip
/// height expansion, or stacked `selection_group` texts while never falsely trimming against
/// unrelated UI rects and preserving multi-column gutters and same-line BiDi/chip joining.
#[doc(hidden)] pub fn clamp_vertical_overlap(
    out: &[Instance],
    sel_rects: &[usize],
    rect: &mut [f32; 4],
    fill: [f32; 4],
    clip: [f32; 4],
) {
    clamp_vertical_overlap_excluding(out, sel_rects, rect, fill, clip, None);
}

fn clamp_vertical_overlap_excluding(
    out: &[Instance],
    sel_rects: &[usize],
    rect: &mut [f32; 4],
    fill: [f32; 4],
    clip: [f32; 4],
    skip: Option<usize>,
) {
    for &idx in sel_rects.iter().rev() {
        if skip == Some(idx) {
            continue;
        }
        if rect[3] <= 0.0 {
            return;
        }
        let Some(i) = out.get(idx) else {
            continue;
        };
        // Keep untagged only until `cur_sid` is plumbed so rects from other spatial scopes cannot overlap-clamp here.
        if i.kind() != Some(crate::render::Kind::Rect) || i.spatial_id() != 0
            || i.params[0] != 0.0
            || i.fill != fill
            || i.clip != clip
            || i.rect[3] <= 0.0
        {
            continue;
        }
        let (r_x0, r_y0, r_x1, r_y1, r_h) = (rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3], rect[3]);
        let (i_x0, i_y0, i_x1, i_y1, i_h) = (i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3], i.rect[3]);
        if !(i_x0 < r_x1 && i_x1 > r_x0) {
            continue;
        }
        if (r_y0 - i_y0).abs() < 0.5 * i_h.min(r_h) {
            continue;
        }
        if i_y0 < r_y0 && i_y1 > r_y0 {
            rect[1] = i_y1;
            rect[3] = (r_y1 - i_y1).max(0.0);
        } else if i_y0 > r_y0 && i_y0 < r_y1 {
            rect[3] = (i_y0 - r_y0).max(0.0);
        }
    }
}

/// Pushes the selection boxes of bytes `a..b` of `layout`, whose top-left draws at `origin`
/// (device px) `k` times its size. Text fields and selectable text both draw through here, so
/// their highlights match.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_selection(
    out: &mut Vec<Instance>,
    sel_rects: &mut Vec<usize>,
    flow: TextFlow<'_>,
    a: usize,
    b: usize,
    origin: [f32; 2],
    k: f32,
    fill: [f32; 4],
    s: f32,
    clip: [f32; 4],
    fade: [f32; 4],
    join_from: usize,
) {
    if flow.is_multi_column() {
        // Multi-column line boxes share y bands across gutters; never bridge them with `extend_run`.
        push_field_selection(out, sel_rects, flow, a, b, origin, k, fill, s, clip, fade);
        return;
    }
    for (bb, _) in flow.range_boxes(a, b, true) {
        let mut rect = super::super::text_marks::pixel_rect(origin, bb, k);
        if !super::super::visibility::rect_in_clip(rect, clip) { continue; }
        clamp_vertical_overlap(out, sel_rects, &mut rect, fill, clip);
        if rect[3] <= 0.0 { continue; }
        let radius = 2.0 * s * k;
        extend_run(out, sel_rects, rect, fill, radius, clip, fade, 40.0 * s * k, join_from);
    }
}

/// A text field's selection: one layout, so no runs to join, and a field's own fill behind it
/// is the field, not a chip the highlight should stretch to.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_field_selection(
    out: &mut Vec<Instance>,
    sel_rects: &mut Vec<usize>,
    layout: TextFlow<'_>,
    a: usize,
    b: usize,
    origin: [f32; 2],
    k: f32,
    fill: [f32; 4],
    s: f32,
    clip: [f32; 4],
    fade: [f32; 4],
) {
    for (bb, _) in layout.range_boxes(a, b, true) {
        let mut rect = super::super::text_marks::pixel_rect(origin, bb, k);
        if !super::super::visibility::rect_in_clip(rect, clip) { continue; }
        clamp_vertical_overlap(out, sel_rects, &mut rect, fill, clip);
        if rect[3] <= 0.0 { continue; }
        let idx = out.len();
        out.push(rect_inst(rect, fill, 2.0 * s * k, clip, fade));
        sel_rects.push(idx);
    }
}

/// Words flowed as separate texts each draw their own highlight. One that starts where a recent
/// one on the same line ended (or after the little gap a chip's icon and padding leave) joins
/// it, so a run reads as one rect with no seams, as tall as the line's tallest text. When
/// something filled was drawn in between (a chip's background), a rect of its own is drawn on
/// top, reaching back to where the last one ended.
#[allow(clippy::too_many_arguments)]
fn extend_run(
    out: &mut Vec<Instance>,
    sel_rects: &mut Vec<usize>,
    mut rect: [f32; 4],
    fill: [f32; 4],
    radius: f32,
    clip: [f32; 4],
    fade: [f32; 4],
    reach: f32,
    join_from: usize,
) {
    let from = out.len().saturating_sub(256).max(join_from);
    let found = sel_rects
        .iter()
        .rev()
        .copied()
        .take_while(|&idx| idx >= join_from)
        .find(|&idx| {
            let Some(i) = out.get(idx) else { return false; };
            let gap = rect[0] - (i.rect[0] + i.rect[2]);
            let overlap = (i.rect[1] + i.rect[3]).min(rect[1] + rect[3]) - i.rect[1].max(rect[1]);
            i.fill == fill
                && i.clip == clip
                && i.radii == [radius; 4]
                && i.kind() == Some(crate::render::Kind::Rect)
                && i.spatial_id() == 0
                && (-1.0..=reach).contains(&gap)
                && overlap > 0.6 * i.rect[3].min(rect[3])
        });
    let Some(at) = found else {
        // First on its line, inside a chip's background: start the highlight at the chip's edge.
        let chip = out[from..]
            .iter()
            .rfind(|i| {
                let overlap = (i.rect[1] + i.rect[3]).min(rect[1] + rect[3]) - i.rect[1].max(rect[1]);
                i.kind() == Some(crate::render::Kind::Rect)
                    && i.spatial_id() == 0
                    && i.fill != fill
                    && i.fill[3] > 0.0
                    && i.rect[0] >= rect[0] - reach
                    && i.rect[0] < rect[0]
                    && i.rect[0] + i.rect[2] > rect[0]
                    && i.rect[3] <= 1.8 * rect[3]
                    && overlap > 0.6 * rect[3]
            })
            .map(|i| i.rect);
        if let Some(c) = chip {
            let (top, bottom) = (c[1].min(rect[1]), (c[1] + c[3]).max(rect[1] + rect[3]));
            rect = [c[0], top, rect[0] + rect[2] - c[0], bottom - top];
            clamp_vertical_overlap(out, sel_rects, &mut rect, fill, clip);
            if rect[3] <= 0.0 {
                return;
            }
        }
        let idx = out.len();
        out.push(rect_inst(rect, fill, radius, clip, fade));
        sel_rects.push(idx);
        return;
    };
    let covered = out[at + 1..]
        .iter()
        .any(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill != fill && i.fill[3] > 0.0);
    let prev_rect = out[at].rect;
    let (top, bottom) = (
        prev_rect[1].min(rect[1]),
        (prev_rect[1] + prev_rect[3]).max(rect[1] + rect[3]),
    );
    if covered {
        let left = (prev_rect[0] + prev_rect[2]).min(rect[0]);
        rect = [left, top, rect[0] + rect[2] - left, bottom - top];
        clamp_vertical_overlap(out, sel_rects, &mut rect, fill, clip);
        if rect[3] <= 0.0 {
            return;
        }
        let idx = out.len();
        out.push(rect_inst(rect, fill, radius, clip, fade));
        sel_rects.push(idx);
        return;
    }
    let mut merged = [
        prev_rect[0],
        top,
        prev_rect[0].max(rect[0] + rect[2]) - prev_rect[0],
        bottom - top,
    ];
    clamp_vertical_overlap_excluding(out, sel_rects, &mut merged, fill, clip, Some(at));
    if merged[3] > 0.0 {
        out[at].rect = merged;
    }
}
