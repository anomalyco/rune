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
    from_ink: [f32; 2],
    ink: [f32; 2],
}

impl Node {
    /// Keep one eligibility check for saving, starting and retaining a glide.
    /// Decorated and interactive runs need their real line boxes at every width.
    pub(in crate::runtime) fn glide_layout(&self) -> Option<&Rc<Layout<Ink>>> {
        if !self.vis.glide_wrap || !self.vis.reflow_motion || !self.has_text()
            || self.input.is_some() || self.run_layout.is_some() || self.elided.is_some()
        {
            return None;
        }
        let t = self.text_spec()?;
        let c = &t.cold;
        if !t.wrap || t.content_str().is_empty() || t.align != Align::Start || t.justify || t.redacted || t.truncate || t.max_lines != 0
            || c.align_y != Align::Start || !c.helps.is_empty() || !c.blocks.is_empty()
            || !t.spans.is_empty() || !c.links.is_empty() || !c.pills.is_empty() || !c.highlights.is_empty()
            || !c.span_boxes.is_empty() || !c.span_styles.is_empty() || !c.text_decorations.is_empty()
            || !c.double_strikes.is_empty() || !c.double_underlines.is_empty() || !c.overlines.is_empty()
            || !c.line_fills.is_empty() || !c.strikes.is_empty() || !c.rings.is_empty() || !c.isolates.is_empty() || !c.replacements.is_empty()
            || c.live.is_some() || t.has_glyph_effects() || t.has_text_gradient() || t.has_text_path()
            || text_layout::needs_inline_placement(t)
        {
            return None;
        }
        self.text_layout()?.single().filter(|l| !l.is_rtl())
    }
}

fn clusters(l: &Layout<Ink>, mut visit: impl FnMut(usize, [f32; 2]) -> bool) -> Option<usize> {
    let mut count = 0;
    for line in l.lines() {
        let m = line.metrics();
        let mut x = m.offset;
        for run in line.runs() {
            if run.is_rtl() { return None; }
            for cluster in run.visual_clusters() {
                // Only whole clusters can be moved as one. A ligature that
                // splits at a new break doesn't have a one-to-one mapping.
                if !cluster.is_ligature_continuation() {
                    if !visit(cluster.text_range().start, [x, m.baseline]) { return None; }
                    count += 1;
                }
                x += cluster.advance();
            }
        }
    }
    Some(count)
}

impl MotionState {
    pub(in crate::runtime) fn track_wrap(&mut self, n: &Node, old: Option<&Node>, frame: MRect, scale: f32) {
        let prev = self.wrap_glides.remove(&n.id);
        let Some(old) = old else { return };
        let (Some(source), Some(target)) = (old.glide_layout(), n.glide_layout()) else { return };
        let (Some(before), Some(spec)) = (old.text_spec(), n.text_spec()) else { return };
        if before.content_str() != spec.content_str() || before.style != spec.style { return; }
        let end = [n.local.w, n.local.h];
        let prev = match prev.filter(|g| Rc::ptr_eq(source, &g.target)) {
            Some(g) if g.matches(n) => {
                self.wrap_glides.insert(n.id, g);
                return;
            }
            g => g,
        };
        if prev.is_none() && source.len() == 1 && target.len() == 1 {
            self.reflow_widths.remove(&n.id);
            return;
        }
        let start = [frame.w, frame.h];
        let size = |l: &Layout<Ink>| [l.width() / scale, text_layout::clamped_height(l, spec, scale) / scale];
        let from_size = prev.as_ref().map_or_else(|| size(source), WrapGlide::size);
        let from_ink = prev.as_ref().map_or(from_size, WrapGlide::ink_size);
        // Equal byte lengths alone don't guarantee equal cluster boundaries.
        // Consume every source origin exactly once, starting at the last painted pose.
        let mut delta = vec![[f32::NAN; 2]; source.text_len()];
        let Some(count) = clusters(source, |at, xy| {
            let shift = prev.as_ref().map_or([0.0; 2], |g| g.offset(at));
            let Some(d) = delta.get_mut(at) else { return false };
            *d = [xy[0] + shift[0], xy[1] + shift[1]];
            true
        }) else { return };
        if clusters(target, |at, xy| {
            let Some(d) = delta.get_mut(at) else { return false };
            d[0] -= xy[0];
            d[1] -= xy[1];
            d[0].is_finite()
        }) != Some(count) { return; }
        self.wrap_glides.insert(n.id, WrapGlide {
            target: target.clone(), delta: delta.into_boxed_slice(),
            start, end, from_size, to_size: size(target), remaining: [1.0; 2],
            from_ink, ink: [1.0; 2],
        });
    }
}

impl WrapGlide {
    pub(in crate::runtime) fn matches(&self, n: &Node) -> bool {
        self.end == [n.local.w, n.local.h] && n.glide_layout().is_some_and(|l| Rc::ptr_eq(l, &self.target))
    }

    pub(super) fn retained_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.delta)
    }

    pub(in crate::runtime) fn sample(&mut self, frame: MRect, pad: [f32; 4]) {
        // Use each edge's own spring: a retarget can widen the column again
        // while the existing height spring is already well on its way down.
        let current = [frame.w, frame.h];
        let fraction = |k: usize| {
            let span = self.start[k] - self.end[k];
            (span.abs() > 1e-4).then(|| ((current[k] - self.end[k]) / span).clamp(0.0, 1.0))
        };
        let (x, y) = (fraction(0), fraction(1));
        self.remaining = [x.or(y).unwrap_or(0.0), y.or(x).unwrap_or(0.0)];

        // Bend around the preceding line: right before up, down before left.
        // The two quadratics are each other's time reversal. Only borrow
        // padding that actually fits, including on a mid-arc retarget.
        let widening = self.end[0] >= self.start[0];
        self.ink = std::array::from_fn(|k| {
            let r = self.remaining[k];
            let curved = if (k == 0) == widening { r * r } else { r * (2.0 - r) };
            let span = self.from_ink[k] - self.to_size[k];
            let room = current[k] + pad[k + 2] - self.to_size[k];
            if span != 0.0 && curved * span > room {
                (room / span).clamp(0.0, 1.0)
            } else {
                curved
            }
        });
    }

    pub(in crate::runtime) fn ink_size(&self) -> [f32; 2] {
        std::array::from_fn(|k| self.to_size[k] + (self.from_ink[k] - self.to_size[k]) * self.ink[k])
    }

    pub(in crate::runtime) fn size(&self) -> [f32; 2] {
        std::array::from_fn(|k| self.to_size[k] + (self.from_size[k] - self.to_size[k]) * self.remaining[k])
    }

    pub(in crate::runtime) fn offset(&self, at: usize) -> [f32; 2] {
        self.delta.get(at).filter(|d| d[0].is_finite()).map_or([0.0; 2], |d| [d[0] * self.ink[0], d[1] * self.ink[1]])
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
