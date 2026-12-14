//! A frame spring interpolates two line layouts, not a sequence of new line breaks.
//! Keep the measured layout on the node. Only the cluster origins move, so a reveal
//! still addresses the same source bytes and landing needs no layout or timer.
use super::*;
use crate::runtime::commit::text_layout;

enum Path {
    // Device pixels by cluster start byte, just like GlyphQuad::byte.
    Wrap(Box<[[f32; 2]]>),
    // Keep earlier chunks visible while the new suffix waits for room.
    Append { cuts: Vec<u32>, dx: f32 },
}

pub(in crate::runtime) struct WrapGlide {
    target: Rc<Layout<Ink>>,
    path: Path,
    axis: usize,
    start: f32,
    end: [f32; 2],
    from_size: [f32; 2],
    to_size: [f32; 2],
    remaining: f32,
    from_ink: [f32; 2],
    ink: [f32; 2],
}

impl Node {
    /// Keep one eligibility check for saving, starting and retaining a glide.
    /// Decorated and interactive runs need their real line boxes at every width.
    pub(in crate::runtime) fn glide_layout(&self) -> Option<&Rc<Layout<Ink>>> {
        if !self.vis.glide_wrap || self.text_spec()?.align != Align::Start { return None; }
        self.plain_layout()
    }

    fn plain_layout(&self) -> Option<&Rc<Layout<Ink>>> {
        if !self.vis.reflow_motion || !self.has_text()
            || self.input.is_some() || self.run_layout.is_some() || self.elided.is_some()
        {
            return None;
        }
        let t = self.text_spec()?;
        let c = &t.cold;
        if !t.wrap || t.content_str().is_empty() || t.justify || t.redacted || t.truncate || t.max_lines != 0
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

fn clusters(l: &Layout<Ink>, bytes: usize, mut visit: impl FnMut(usize, [f32; 2]) -> bool) -> Option<usize> {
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
                    let at = cluster.text_range().start;
                    if at >= bytes { return Some(count); }
                    if cluster.text_range().end > bytes || !visit(at, [x, m.baseline]) { return None; }
                    count += 1;
                }
                x += cluster.advance();
            }
        }
    }
    Some(count)
}

impl MotionState {
    pub(in crate::runtime) fn track_wrap(&mut self, n: &Node, old: Option<&Node>, frame: MRect, scale: f32, incoming: bool) {
        let prev = self.wrap_glides.remove(&n.id);
        let Some(old) = old else { return };
        let (Some(source), Some(target)) = (old.plain_layout(), n.plain_layout()) else { return };
        let (Some(before), Some(spec)) = (old.text_spec(), n.text_spec()) else { return };
        let (a, b) = (before.content_str(), spec.content_str());
        if before.style != spec.style || before.align != spec.align || (a != b && !(incoming && b.starts_with(a))) { return; }
        let end = [n.local.w, n.local.h];
        let prev = match prev.filter(|g| Rc::ptr_eq(source, &g.target)) {
            Some(g) if g.matches(n) => {
                self.wrap_glides.insert(n.id, g);
                return;
            }
            g => g,
        };
        let single = source.len() == 1 && target.len() == 1;
        let start = [frame.w, frame.h];
        let size = |l: &Layout<Ink>| [l.width() / scale, text_layout::clamped_height(l, spec, scale) / scale];
        let from_size = prev.as_ref().map_or_else(|| size(source), WrapGlide::size);
        let from_ink = prev.as_ref().map_or(from_size, WrapGlide::ink_size);
        if single && prev.as_ref().is_none_or(|g| g.line_shift().is_some()) {
            self.reflow_widths.remove(&n.id);
            if incoming && (a != b || prev.is_some()) && frame.w < end[0] {
                // A longer value can move its left edge even in an end-aligned
                // column. Start at the actual prefix, not at the final line
                // translated backwards by the entire change in column width.
                let x = |l: &Layout<Ink>| l.get(0).unwrap().metrics().offset;
                let dx = x(source) - x(target) + prev.as_ref().and_then(WrapGlide::line_shift).unwrap_or(0.0);
                let mut cuts = match prev.map(|g| g.path) {
                    Some(Path::Append { cuts, .. }) => cuts,
                    _ => Vec::new(),
                };
                if a != b { cuts.push(a.len() as u32); }
                self.wrap_glides.insert(n.id, WrapGlide {
                    target: target.clone(), path: Path::Append { cuts, dx },
                    axis: 0, start: frame.w, end, from_size, to_size: size(target), remaining: 1.0,
                    from_ink, ink: [1.0; 2],
                });
            }
            return;
        }
        if !n.vis.glide_wrap || spec.align != Align::Start { return; }
        // Match every source cluster exactly once. An appended suffix has
        // no offset: it reveals in place as the clip opens.
        let bytes = source.text_len();
        let mut delta = vec![[f32::NAN; 2]; bytes];
        let Some(count) = clusters(source, bytes, |at, xy| {
            let Some(d) = delta.get_mut(at) else { return false };
            *d = xy;
            true
        }) else { return };
        let mut same_wrap = true;
        if clusters(target, bytes, |at, xy| {
            let Some(d) = delta.get_mut(at) else { return false };
            same_wrap &= *d == xy;
            let shift = prev.as_ref().map_or([0.0; 2], |g| g.offset(at));
            *d = [d[0] - xy[0] + shift[0], d[1] - xy[1] + shift[1]];
            d[0].is_finite()
        }) != Some(count) { return; }
        // A wider column need not move a single destination glyph. Keep the
        // original arc on its uninterrupted height spring in that case.
        if same_wrap {
            let Some(mut g) = prev else {
                self.reflow_widths.remove(&n.id);
                return;
            };
            if g.end[g.axis] == end[g.axis] && g.end[1] == end[1] {
                g.target = target.clone();
                g.end = end;
                self.wrap_glides.insert(n.id, g);
                return;
            }
        }
        // A new line break at equal height must not follow a nearly finished
        // height spring. On reversal also skip a height already crossing its goal.
        let dh = (start[1] - end[1]).abs();
        let axis = usize::from(old.local.h != end[1] && (dh > 1.0 || dh >= (start[0] - end[0]).abs()));
        self.wrap_glides.insert(n.id, WrapGlide {
            target: target.clone(), path: Path::Wrap(delta.into_boxed_slice()),
            axis, start: start[axis], end, from_size, to_size: size(target), remaining: 1.0,
            from_ink, ink: [1.0; 2],
        });
    }
}

impl WrapGlide {
    pub(in crate::runtime) fn matches(&self, n: &Node) -> bool {
        let layout = match self.path {
            Path::Wrap(_) => n.glide_layout(),
            Path::Append { .. } => n.plain_layout(),
        };
        self.end == [n.local.w, n.local.h] && layout.is_some_and(|l| Rc::ptr_eq(l, &self.target))
    }

    pub(super) fn retained_bytes(&self) -> usize {
        match &self.path {
            Path::Wrap(delta) => std::mem::size_of_val(&**delta),
            Path::Append { cuts, .. } => cuts.capacity() * std::mem::size_of::<u32>(),
        }
    }

    pub(in crate::runtime) fn line_shift(&self) -> Option<f32> {
        match self.path {
            Path::Append { dx, .. } => Some(dx * self.remaining),
            Path::Wrap(_) => None,
        }
    }

    pub(in crate::runtime) fn separates(&self, a: u32, b: u32) -> bool {
        match &self.path {
            Path::Append { cuts, .. } => cuts.partition_point(|&at| at <= a) != cuts.partition_point(|&at| at <= b),
            Path::Wrap(delta) => (a as usize) < delta.len() && (b as usize) >= delta.len(),
        }
    }

    pub(in crate::runtime) fn sample(&mut self, frame: MRect, pad: [f32; 4]) {
        // A line change is one path. Width can retarget while the same
        // baseline rises; only use width as a clock for equal-height wraps.
        let current = [frame.w, frame.h];
        let axis = self.axis;
        let travel = self.start - self.end[axis];
        self.remaining = if travel.abs() > 1e-4 {
            ((current[axis] - self.end[axis]) / travel).clamp(0.0, 1.0)
        } else { 0.0 };

        // Bend around the preceding line: right before up, down before left.
        // The two quadratics are each other's time reversal. Only borrow
        // padding that actually fits, including on a mid-arc retarget.
        let widening = if axis == 1 { travel > 0.0 } else { travel <= 0.0 };
        self.ink = std::array::from_fn(|k| {
            let r = self.remaining;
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
        std::array::from_fn(|k| self.to_size[k] + (self.from_size[k] - self.to_size[k]) * self.remaining)
    }

    pub(in crate::runtime) fn offset(&self, at: usize) -> [f32; 2] {
        let Path::Wrap(delta) = &self.path else { return [0.0; 2] };
        delta.get(at).filter(|d| d[0].is_finite()).map_or([0.0; 2], |d| [d[0] * self.ink[0], d[1] * self.ink[1]])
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
