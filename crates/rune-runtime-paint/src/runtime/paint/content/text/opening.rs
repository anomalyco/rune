//! Joining text keeps its measured lines. Resolve the pen phase before
//! rasterization and use one clearance for all the ink in a word.
use super::*;

#[doc(hidden)] pub struct Opening {
    pub gain: [f32; 3],
    pub clip: [f32; 4],
    pub words: Vec<Word>,
}

// Only decorated text needs the word windows after emitting its glyphs.
#[doc(hidden)] pub struct Word {
    line: u32,
    ink: [f32; 2],
    neighbors: [f32; 2],
    bytes: [u32; 2],
    dx: f32,
    alpha: f32,
}

impl Word {
    // Only split a decoration *between* words that it actually covers.
    // Otherwise a leading icon or pill padding belongs to the preceding word.
    fn portion(&self, left: f32, right: f32) -> Option<(f32, f32)> {
        let [x0, x1] = self.ink;
        if x1 <= left || x0 >= right { return None; }
        let [prev, next] = self.neighbors;
        let lo = if prev > left { left.max(((prev + x0) * 0.5).round()) } else { left };
        let hi = if next < right { right.min(((x1 + next) * 0.5).round()) } else { right };
        (lo < hi).then_some((lo, hi))
    }
}
#[doc(hidden)] pub fn breakable_space(c: char) -> bool {
    // Non-breaking glue includes the narrow pads around inline code.
    c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{2007}' | '\u{202f}')
}

impl Opening {
    // Parley falls back to Start only on the overflowing line. Its break
    // width includes fit slack and can differ from the frame's width.
    #[doc(hidden)] pub fn shift(&self, line: &crate::text::LineView<'_>, rtl: bool) -> f32 {
        let m = line.metrics();
        let width = m.inline_max_coord - m.inline_min_coord - m.indent;
        if m.advance - m.hanging_advance <= width { 0.0 }
        else if rtl { -self.gain[1] } else { self.gain[0] }
    }

    fn visible(&self, leaf: &TextLeaf, shift: f32, [left, right, bottom]: [f32; 3]) -> f32 {
        let [l, r, b] = self.gain;
        let clip = intersect(leaf.clip, self.clip);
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
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn word(
        &mut self, leaf: &TextLeaf, line: u32, shift: f32, neighbors: [f32; 2],
        mut ink: [f32; 3], alpha: f32, bytes: [u32; 2], decos: &[PaintedDeco], rich: bool,
    ) -> f32 {
        // Determine rest clipping from the union, not the narrowest piece.
        // A short strike on an overflowing word must not hide that word.
        let dx = shift * leaf.tk;
        let mut word = Word { line, ink: [ink[0], ink[1]], neighbors, bytes, dx, alpha };
        let start = decos.partition_point(|d| d.line_index < line);
        for d in decos[start..].iter().take_while(|d| d.line_index == line) {
            let [x, y, w, h] = d.rect;
            if let Some((left, right)) = word.portion(x + dx, x + dx + w) {
                ink = [ink[0].min(left), ink[1].max(right), ink[2].max(y + h)];
            }
        }
        let alpha = alpha.min(self.visible(leaf, shift, ink));
        if rich {
            word.alpha = alpha;
            self.words.push(word);
        }
        alpha
    }

    #[doc(hidden)] pub fn decoration(&self, leaf: &TextLeaf, d: &PaintedDeco, reveal: impl Fn(u32) -> f32, out: &mut Vec<Instance>) {
        let start = self.words.partition_point(|w| w.line < d.line_index);
        let tail = &self.words[start..];
        let line = &tail[..tail.partition_point(|w| w.line == d.line_index)];
        let Some(first) = line.first() else { return };
        let [x, y, w, h] = d.rect;
        let x = x + first.dx;
        let parts = line.iter().filter_map(|word| {
            if word.alpha <= 0.0 { return None; }
            let (left, right) = word.portion(x, x + w)?;
            let a = word.alpha * reveal(d.byte.clamp(word.bytes[0], word.bytes[1]));
            (a > 0.0).then_some((left, right, a))
        });
        // One silhouette, including its corners, border and pattern origin.
        // A differing alpha changes only the clip, never the shape at the seam.
        let Some((left, _, _)) = parts.clone().next() else { return };
        let Some((_, right, _)) = parts.clone().next_back() else { return };
        let rect = [left, y, right - left, h];
        let mut parts = parts.peekable();
        while let Some((lo, mut hi, a)) = parts.next() {
            while let Some((_, end, _)) = parts.next_if(|&(next, _, alpha)| next == hi && alpha == a) {
                hi = end;
            }
            let mut inst = deco::instance(leaf, d, rect, a);
            if d.pattern.is_some() {
                inst.uv[2] += left - x;
            } else if rect[2] < w {
                let half = rect[2].min(h) * 0.5;
                inst.radii = inst.radii.map(|r| r.min(half));
            }
            if lo > left || hi < right {
                if lo > left { inst.clip[0] = inst.clip[0].max(lo); }
                if hi < right { inst.clip[2] = inst.clip[2].min(hi); }
                inst.fade = crate::render::pack_fade(leaf.fade, leaf.clip, inst.clip);
            }
            out.push(inst);
        }
    }

    #[doc(hidden)] pub fn inline(&self, leaf: &TextLeaf, flow: crate::text::TextFlow<'_>, at: u32, rect: [f32; 4]) -> (f32, f32) {
        if let Some(word) = self.words.iter().find(|w| w.bytes[0] <= at && at <= w.bytes[1]) {
            return (word.dx, word.alpha);
        }
        // A replacement (for example inline math) can be the entire
        // line: it has an inline box but no glyph masks to carry it.
        let byte = at as usize;
        let p = flow.piece_at(byte);
        let (li, _) = flow.visual_line(byte, crate::text::Affinity::Downstream);
        let shift = p.layout.get(li.saturating_sub(flow.piece_line_offset(&p)))
            .map_or(0.0, |l| self.shift(&l, p.layout.is_rtl()));
        let [x, y, w, h] = rect;
        let dx = shift * leaf.tk;
        (dx, self.visible(leaf, shift, [x + dx, x + dx + w, y + h]))
    }
}
