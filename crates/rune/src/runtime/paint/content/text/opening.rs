//! Joining text keeps its measured lines. Move masks, pens and decorations
//! together and reveal one whole word at a time.
use super::*;

pub(super) struct Opening {
    pub gain: [f32; 3],
    pub clip: [f32; 4],
    pub first: usize,
}

impl Opening {
    // Parley falls back to Start only on the overflowing line. Its break
    // width includes fit slack and can differ from the frame's width.
    pub(super) fn shift(&self, line: &parley::Line<'_, Ink>, rtl: bool) -> f32 {
        let m = line.metrics();
        let width = m.inline_max_coord - m.inline_min_coord - m.indent;
        if m.advance - m.hanging_advance <= width { 0.0 }
        else if rtl { -self.gain[1] } else { self.gain[0] }
    }

    pub(super) fn place(g: &mut GlyphQuad, dx: f32) {
        if dx == 0.0 { return; }
        g.rect[0] += dx;
        if let Some(o) = &mut g.outline { o.pen[0] += dx; }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn word(
        &self, leaf: &TextLeaf, line: u32, shift: f32, [lo, hi]: [f32; 2],
        ink: [f32; 3], mut alpha: f32, reveal: impl Fn(u32) -> f32,
        decos: &[PaintedDeco], instances: &mut Vec<Instance>,
    ) -> f32 {
        let [l, r, b] = self.gain;
        let clip = intersect(leaf.clip, self.clip);
        let visible = |[left, right, bottom]: [f32; 3]| {
            let mut a = 1.0f32;
            let room = [left - clip[0], clip[2] - right, clip[3] - bottom];
            for (now, more) in room.into_iter().zip([l - shift, r + shift, b]) {
                // An overwide word keeps its ordinary clip even at rest.
                let rest = now + more * leaf.tk;
                if more > 0.0 && rest > 0.0 {
                    a = a.min((now / rest.min(4.0 * leaf.s * leaf.tk)).max(0.0));
                }
            }
            a
        };
        alpha = alpha.min(visible(ink));
        if alpha == 0.0 || decos.is_empty() { return alpha; }

        // A single stroke or background can cross several words. Split
        // in the intervening whitespace, keeping the visible prefix.
        let dx = shift * leaf.tk;
        let first = decos.partition_point(|d| d.line_index < line);
        let parts = decos[first..].iter().enumerate().take_while(|(_, d)| d.line_index == line)
            .filter_map(|(i, d)| {
                let [x, y, w, h] = d.rect;
                let left = (x + dx).max(lo);
                let right = (x + dx + w).min(hi);
                (left < right).then_some((self.first + first + i, d, [left, y, right - left, h]))
            });
        for (_, _, [x, y, w, h]) in parts.clone() {
            alpha = alpha.min(visible([x, x + w, y + h]));
        }
        for (slot, d, rect) in parts {
            let a = alpha * reveal(d.byte);
            if a <= 0.0 { continue; }
            let part = deco::instance(leaf, d, rect, a);
            let prev = &mut instances[slot];
            if prev.rect[2] == 0.0 {
                *prev = part;
            } else if prev.fill == part.fill && prev.border == part.border && prev.rect[0] + prev.rect[2] == rect[0] {
                prev.rect[2] = rect[0] + rect[2] - prev.rect[0];
            } else {
                instances.push(part);
            }
        }
        alpha
    }
}
