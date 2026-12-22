//! A frame spring interpolates two line layouts, not a sequence of new line breaks.
//! Keep the measured layout on the node. Only the cluster origins move, so a reveal
//! still addresses the same source bytes and landing needs no layout or timer.
use super::*;
use crate::runtime::commit::text_layout;

enum Path {
    // Device pixels by cluster start byte, just like GlyphQuad::byte.
    Wrap(Box<[[f32; 2]]>),
    Append { dx: f32 },
}

/// Pre-commit layout snapshot of a moved `WrapGlide`-eligible text node, recorded lazily right
/// before measurement or text layout drops/overwrites it so `ReusedSpan::moved` stays `true`.
#[doc(hidden)] pub type DepartingGlide =
    (Rc<BrokenParagraph>, crate::TextStyle, Align);
#[doc(hidden)] pub type DepartingGlides = rune_core::fx::FxHashMap<NodeId, DepartingGlide>;

/// Records `n`'s current `glide_layout` before a commit pass drops or overwrites it. Keeps the
/// earliest snapshot per `NodeId` across multi-pass measurement retries.
#[inline]
#[doc(hidden)] pub fn record_departing_glide(glides: &mut DepartingGlides, n: &Node) {
    if n.vis.reflow_motion
        && let Some(layout) = n.glide_layout()
        && let Some(spec) = n.text_spec()
    {
        glides
            .entry(n.id)
            .or_insert_with(|| (layout.clone(), spec.style, spec.align));
    }
}

#[doc(hidden)] pub struct WrapGlide {
    target: Rc<BrokenParagraph>,
    path: Path,
    // A later width retarget must not join a still-clipped suffix to old ink.
    cuts: Vec<u32>,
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
    #[doc(hidden)] pub fn glide_layout(&self) -> Option<&Rc<BrokenParagraph>> {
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
            || !c.line_fills.is_empty() || !c.strikes.is_empty() || !c.rings.is_empty() || !c.isolates_slice().is_empty() || !c.replacements.is_empty()
            || c.live.is_some() || t.has_glyph_effects() || t.has_text_gradient() || t.has_text_path()
            || text_layout::needs_inline_placement(t)
        {
            return None;
        }
        let layout = self.text_layout()?.single()?;
        // The previous line owns the prefix's resting pen. Retain it through
        // commit for an aligned append, even though it has no wrap arc.
        let wrap = self.vis.glide_wrap && t.align == Align::Start;
        let line = t.reveal >= 0.0 && t.align != Align::Start && layout.len() == 1;
        ((wrap || line) && !layout.is_rtl()).then_some(layout)
    }
}

fn clusters(l: &BrokenParagraph, bytes: usize, mut visit: impl FnMut(usize, [f32; 2]) -> bool) -> Option<usize> {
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
    #[doc(hidden)] pub fn track_wrap(
        &mut self,
        n: &Node,
        new_size: (f32, f32),
        old: Option<&Node>,
        old_h: f32,
        frame: MRect,
        scale: f32,
        incoming: bool,
        departing_glides: &DepartingGlides,
    ) {
        let prev = self.wrap_glides.remove(&n.id);
        let Some(old) = old else { return };
        if let Some(g) = prev.as_ref() && g.matches(n, new_size) {
            self.wrap_glides.insert(n.id, prev.unwrap());
            return;
        }
        let Some(target) = n.glide_layout() else { return };
        let Some(spec) = n.text_spec() else { return };
        let b = spec.content_str();
        let (source, a) = if !std::ptr::eq(old, n) && let Some(src) = old.glide_layout() {
            let Some(before) = old.text_spec() else { return };
            if before.style != spec.style || before.align != spec.align { return; }
            let a = before.content_str();
            if a != b && !(incoming && b.starts_with(a)) { return; }
            (src, a)
        } else if std::ptr::eq(old, n) || old.is_moved_stub() {
            if let Some((src, style, align)) = departing_glides.get(&n.id) {
                if *style != spec.style || *align != spec.align { return; }
                (src, b)
            } else if prev.as_ref().is_some_and(|g| Rc::ptr_eq(target, &g.target)) {
                (target, b)
            } else {
                if n.vis.glide_wrap && spec.align == Align::Start {
                    self.reflow_widths.remove(&n.id);
                }
                return;
            }
        } else {
            return;
        };
        let end = [new_size.0, new_size.1];
        let mut prev = prev.filter(|g| Rc::ptr_eq(source, &g.target));
        let mut cuts = prev.as_mut().map_or_else(Vec::new, |g| std::mem::take(&mut g.cuts));
        if a != b { cuts.push(a.len() as u32); }
        let single = source.len() == 1 && target.len() == 1;
        let start = [frame.w, frame.h];
        let size = |l: &BrokenParagraph| [l.width() / scale, text_layout::clamped_height(l, spec, scale) / scale];
        let from_size = prev.as_ref().map_or_else(|| size(source), WrapGlide::size);
        let from_ink = prev.as_ref().map_or(from_size, WrapGlide::ink_size);
        if single && prev.as_ref().is_none_or(|g| g.line_shift().is_some()) {
            self.reflow_widths.remove(&n.id);
            if incoming && (a != b || prev.is_some()) && frame.w < end[0] {
                // A longer value can move its left edge even in an end-aligned
                // column. Start at the actual prefix, not at the final line
                // translated backwards by the entire change in column width.
                let x = |l: &BrokenParagraph| l.get(0).unwrap().metrics().offset;
                let dx = x(source) - x(target) + prev.as_ref().and_then(WrapGlide::line_shift).unwrap_or(0.0);
                self.wrap_glides.insert(n.id, WrapGlide {
                    target: target.clone(), path: Path::Append { dx }, cuts,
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
        if same_wrap && prev.is_none() && cuts.is_empty() {
            self.reflow_widths.remove(&n.id);
            return;
        }
        if same_wrap && let Some(mut g) = prev && g.end[g.axis] == end[g.axis] && g.end[1] == end[1] {
            g.target = target.clone();
            g.cuts = cuts;
            g.end = end;
            self.wrap_glides.insert(n.id, g);
            return;
        }
        // A new line break at equal height must not follow a nearly finished
        // height spring. On reversal also skip a height already crossing its goal.
        let dh = (start[1] - end[1]).abs();
        let axis = usize::from(old_h != end[1] && (dh > 1.0 || dh >= (start[0] - end[0]).abs()));
        self.wrap_glides.insert(n.id, WrapGlide {
            target: target.clone(), path: Path::Wrap(delta.into_boxed_slice()), cuts,
            axis, start: start[axis], end, from_size, to_size: size(target), remaining: 1.0,
            from_ink, ink: [1.0; 2],
        });
    }
}

impl WrapGlide {
    #[doc(hidden)] pub fn matches(&self, n: &Node, size: (f32, f32)) -> bool {
        self.end == [size.0, size.1] && n.glide_layout().is_some_and(|l| Rc::ptr_eq(l, &self.target))
    }

    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let bytes = self.cuts.capacity() * std::mem::size_of::<u32>();
        match &self.path {
            Path::Wrap(delta) => bytes + std::mem::size_of_val(&**delta),
            Path::Append { .. } => bytes,
        }
    }

    #[doc(hidden)] pub fn line_shift(&self) -> Option<f32> {
        match self.path {
            Path::Append { dx } => Some(dx * self.remaining),
            Path::Wrap(_) => None,
        }
    }

    #[doc(hidden)] pub fn separates(&self, a: u32, b: u32) -> bool {
        let i = self.cuts.partition_point(|&at| at <= a);
        self.cuts.get(i).is_some_and(|&at| at <= b)
    }

    #[doc(hidden)] pub fn sample(&mut self, frame: MRect, pad: [f32; 4]) {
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

    #[doc(hidden)] pub fn ink_size(&self) -> [f32; 2] {
        std::array::from_fn(|k| self.to_size[k] + (self.from_ink[k] - self.to_size[k]) * self.ink[k])
    }

    #[doc(hidden)] pub fn size(&self) -> [f32; 2] {
        std::array::from_fn(|k| self.to_size[k] + (self.from_size[k] - self.to_size[k]) * self.remaining)
    }

    #[doc(hidden)] pub fn offset(&self, at: usize) -> [f32; 2] {
        let Path::Wrap(delta) = &self.path else { return [0.0; 2] };
        delta.get(at).filter(|d| d[0].is_finite()).map_or([0.0; 2], |d| [d[0] * self.ink[0], d[1] * self.ink[1]])
    }
}
