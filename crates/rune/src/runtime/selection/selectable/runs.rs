//! Drawing a selection's highlight: the line boxes of the selected bytes, joined into one rect
//! per run of words flowed as separate texts.
use super::*;

/// Pushes the selection boxes of bytes `a..b` of `layout`, whose top-left draws at `origin`
/// (device px) `k` times its size. Text fields and selectable text both draw through here, so
/// their highlights match.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn push_selection(out: &mut Vec<Instance>, flow: TextFlow<'_>, a: usize, b: usize, origin: [f32; 2], k: f32,
    fill: [f32; 4], s: f32, clip: [f32; 4], fade: [f32; 4], join_from: usize) {
    if flow.is_multi_column() {
        // Multi-column line boxes share y bands across gutters; never bridge them with `extend_run`.
        push_field_selection(out, flow, a, b, origin, k, fill, s, clip, fade);
        return;
    }
    for (bb, _) in flow.range_boxes(a, b, true) {
        let rect = super::super::text_marks::pixel_rect(origin, bb, k);
        if !super::super::visibility::rect_in_clip(rect, clip) { continue; }
        let radius = 2.0 * s * k;
        extend_run(out, rect, fill, radius, clip, fade, 40.0 * s * k, join_from);
    }
}

/// A text field's selection: one layout, so no runs to join, and a field's own fill behind it
/// is the field, not a chip the highlight should stretch to.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn push_field_selection(out: &mut Vec<Instance>, layout: TextFlow<'_>, a: usize, b: usize, origin: [f32; 2], k: f32,
    fill: [f32; 4], s: f32, clip: [f32; 4], fade: [f32; 4]) {
    for (bb, _) in layout.range_boxes(a, b, true) {
        let rect = super::super::text_marks::pixel_rect(origin, bb, k);
        if !super::super::visibility::rect_in_clip(rect, clip) { continue; }
        out.push(rect_inst(rect, fill, 2.0 * s * k, clip, fade));
    }
}

/// Words flowed as separate texts each draw their own highlight. One that starts where a recent
/// one on the same line ended (or after the little gap a chip's icon and padding leave) joins
/// it, so a run reads as one rect with no seams, as tall as the line's tallest text. When
/// something filled was drawn in between (a chip's background), a rect of its own is drawn on
/// top, reaching back to where the last one ended.
#[allow(clippy::too_many_arguments)]
fn extend_run(out: &mut Vec<Instance>, mut rect: [f32; 4], fill: [f32; 4], radius: f32, clip: [f32; 4], fade: [f32; 4], reach: f32, join_from: usize) {
    let from = out.len().saturating_sub(256).max(join_from);
    let found = out[from..].iter().rposition(|i| {
        let gap = rect[0] - (i.rect[0] + i.rect[2]);
        let overlap = (i.rect[1] + i.rect[3]).min(rect[1] + rect[3]) - i.rect[1].max(rect[1]);
        i.fill == fill && i.clip == clip && i.radii == [radius; 4] && i.params[1] == crate::render::KIND_RECT
            && (-1.0..=reach).contains(&gap) && overlap > 0.6 * i.rect[3].min(rect[3])
    }).map(|k| from + k);
    let Some(at) = found else {
        // First on its line, inside a chip's background: start the highlight at the chip's edge.
        let chip = out[from..].iter().rev().find(|i| {
            let overlap = (i.rect[1] + i.rect[3]).min(rect[1] + rect[3]) - i.rect[1].max(rect[1]);
            i.params[1] == crate::render::KIND_RECT && i.fill != fill && i.fill[3] > 0.0 && i.rect[0] >= rect[0] - reach && i.rect[0] < rect[0]
                && i.rect[0] + i.rect[2] > rect[0] && i.rect[3] <= 1.8 * rect[3] && overlap > 0.6 * rect[3]
        }).map(|i| i.rect);
        if let Some(c) = chip {
            let (top, bottom) = (c[1].min(rect[1]), (c[1] + c[3]).max(rect[1] + rect[3]));
            rect = [c[0], top, rect[0] + rect[2] - c[0], bottom - top];
        }
        return out.push(rect_inst(rect, fill, radius, clip, fade));
    };
    let covered = out[at + 1..].iter().any(|i| i.params[1] == crate::render::KIND_RECT && i.fill != fill && i.fill[3] > 0.0);
    let prev = &mut out[at];
    let (top, bottom) = (prev.rect[1].min(rect[1]), (prev.rect[1] + prev.rect[3]).max(rect[1] + rect[3]));
    if covered {
        let left = (prev.rect[0] + prev.rect[2]).min(rect[0]);
        rect = [left, top, rect[0] + rect[2] - left, bottom - top];
        return out.push(rect_inst(rect, fill, radius, clip, fade));
    }
    prev.rect[2] = prev.rect[0].max(rect[0] + rect[2]) - prev.rect[0];
    prev.rect[1] = top;
    prev.rect[3] = bottom - top;
}
