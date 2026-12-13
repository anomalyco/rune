//! A frame spring interpolates two line layouts, not a sequence of new line breaks.
//! Keep the measured layout on the node. Only the cluster origins move, so a reveal
//! still addresses the same source bytes and landing needs no layout or timer.
use super::*;
use crate::runtime::commit::text_layout;

pub(in crate::runtime) struct WrapGlide {
    target: Rc<Layout<Ink>>,
    // Device pixels by cluster start byte, just like GlyphQuad::byte.
    delta: Box<[[f32; 2]]>,
    start: [f32; 2],
    end: [f32; 2],
    from_size: [f32; 2],
    to_size: [f32; 2],
    remaining: [f32; 2],
}

fn clusters(l: &Layout<Ink>, mut visit: impl FnMut(usize, [f32; 2])) {
    for line in l.lines() {
        let m = line.metrics();
        let mut x = m.offset;
        for run in line.runs() {
            for cluster in run.visual_clusters() {
                visit(cluster.text_range().start, [x, m.baseline]);
                x += cluster.advance();
            }
        }
    }
}

impl MotionState {
    pub(in crate::runtime) fn track_wrap(&mut self, n: &Node, old: Option<&Node>, frame: MRect, scale: f32) {
        let Some(spec) = n.text_spec() else { return };
        // Embedded children need real line boxes to follow, not just moving ink.
        if n.input.is_some() || spec.redacted || spec.cold.live.is_some() || spec.max_lines != 0
            || spec.truncate || n.run_layout.is_some() || text_layout::needs_inline_placement(spec)
            || spec.has_glyph_effects() || spec.has_text_path()
        {
            self.wrap_glides.remove(&n.id);
            return;
        }
        let Some(target) = n.text_layout().and_then(TextLayout::single) else {
            self.wrap_glides.remove(&n.id);
            return;
        };
        let end = [n.local.w, n.local.h];
        if self.wrap_glides.get(&n.id).is_some_and(|g| g.end == end && Rc::ptr_eq(target, &g.target)) {
            return;
        }
        let prev = self.wrap_glides.remove(&n.id);
        let Some(old) = old else { return };
        let Some(source) = prev.as_ref().map(|g| &g.target).or_else(|| old.text_layout()?.single()) else { return };
        if old.text_spec().is_some_and(|before| !spec.content_str().starts_with(before.content_str())) { return; }
        // Most labels stay on one line, flush with the same edge. They
        // need neither a glyph track nor the live line breaker.
        if prev.is_none() && source.len() == 1 && target.len() == 1
            && source.get(0).map(|l| l.metrics().offset) == target.get(0).map(|l| l.metrics().offset)
        {
            self.reflow_widths.remove(&n.id);
            return;
        }
        let start = [frame.w, frame.h];
        let size = |l: &Layout<Ink>| [l.width() / scale, text_layout::clamped_height(l, spec, scale) / scale];
        let from_size = prev.as_ref().map_or_else(|| size(source), WrapGlide::size);
        // A second commit can arrive during travel. Start each surviving cluster
        // at its last painted position, not at the previous destination.
        let mut delta = vec![[0.0; 2]; source.text_len().min(target.text_len())];
        clusters(source, |at, xy| {
            if let Some(d) = delta.get_mut(at) {
                let shift = prev.as_ref().map_or([0.0; 2], |g| g.offset(at));
                *d = [xy[0] + shift[0], xy[1] + shift[1]];
            }
        });
        clusters(target, |at, xy| {
            if let Some(d) = delta.get_mut(at) {
                d[0] -= xy[0];
                d[1] -= xy[1];
            }
        });
        self.wrap_glides.insert(n.id, WrapGlide {
            target: target.clone(), delta: delta.into_boxed_slice(),
            start, end, from_size, to_size: size(target), remaining: [1.0; 2],
        });
    }
}

impl WrapGlide {
    pub(super) fn retained_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.delta)
    }

    pub(in crate::runtime) fn sample(&mut self, frame: MRect) {
        // Use each edge's own spring: a retarget can widen the column again
        // while the existing height spring is already well on its way down.
        let current = [frame.w, frame.h];
        let fraction = |k: usize| {
            let span = self.start[k] - self.end[k];
            (span.abs() > 1e-4).then(|| ((current[k] - self.end[k]) / span).clamp(0.0, 1.0))
        };
        let (x, y) = (fraction(0), fraction(1));
        self.remaining = [x.or(y).unwrap_or(0.0), y.or(x).unwrap_or(0.0)];
    }

    pub(in crate::runtime) fn size(&self) -> [f32; 2] {
        std::array::from_fn(|k| self.to_size[k] + (self.from_size[k] - self.to_size[k]) * self.remaining[k])
    }

    pub(in crate::runtime) fn offset(&self, at: usize) -> [f32; 2] {
        self.delta.get(at).map_or([0.0; 2], |d| [d[0] * self.remaining[0], d[1] * self.remaining[1]])
    }

    pub(in crate::runtime) fn place(&self, quads: &mut [GlyphQuad], raster: f32) {
        for q in quads {
            let [dx, dy] = self.offset(q.byte as usize).map(|v| v * raster);
            q.rect[0] += dx;
            q.rect[1] += dy;
            if let Some(outline) = &mut q.outline {
                outline.pen[0] += dx;
                outline.pen[1] += dy;
            }
        }
    }
}
