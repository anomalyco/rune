//! Paint-time [`Shape`] builder and revision tracking for `El::shape_with`,
//! `El::shape_with_rev`, `El::shape_with_live`, and `El::live_shape`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::shape::{Op, Shape};

/// Returns `true` when `shape` contains operations that cannot be translated bit-exactly by a
/// 1/64-px fractional scroll/pose shift: unboxed window-snapped `Op::Rect` / `Op::RectGradient`,
/// expanded (square-cap, dashed, non-round styled, or translucent multi-segment) strokes,
/// diagram paths, or sliced gradient meshes.
pub(crate) fn shape_has_unshiftable_ops(shape: &Shape) -> bool {
    shape.ops.iter().any(|op| match op {
        Op::Hidden => false,
        Op::Rect { .. } | Op::RectCorners(..) => shape.view_box.is_none(),
        Op::RectGradient { gradient, .. } => {
            shape.view_box.is_none()
                || !match gradient.kind() {
                    crate::shape::GradientKind::LinearAngle { .. } => true,
                    crate::shape::GradientKind::Radial { rotation, .. } => rotation.abs() <= 1e-6,
                    _ => false,
                }
        }
        Op::Stroke { points, closed, cap, color, .. } => {
            let count = if *closed { points.len() } else { points.len().saturating_sub(1) };
            *cap == crate::LineCap::Square || (color.a < 0.9995 && count > 1)
        }
        Op::Segment { cap, .. } => *cap == crate::LineCap::Square,
        Op::StrokeStyled(styled) => {
            let single_open = !styled.closed && styled.points.len() == 2;
            let round_solid = styled.style.cap() == crate::LineCap::Round
                && styled.style.join() == crate::shape::LineJoin::Round;
            styled.style.is_dashed()
                || styled.style.cap() == crate::LineCap::Square
                || !(single_open || (styled.color.a >= 0.9995 && round_solid))
        }
        Op::Fill { .. } | Op::FillCompound { .. } | Op::FillArea { .. } | Op::Tris(..) => false,
        Op::FillDiagram { .. }
        | Op::FillGradient { .. }
        | Op::FillCompoundGradient { .. }
        | Op::FillAreaGradient { .. } => true,
    })
}

/// Returns `true` when `shape` contains operations that can emit non-quantized / expanded-stroke
/// or gradient triangles whose `f32` vertices are not associative under `Instance::translate`.
pub(crate) fn shape_has_unquantized_op(shape: &Shape) -> bool {
    use crate::shape::LineCap;
    shape.ops.iter().any(|op| match op {
        Op::Stroke { points, closed, cap, .. } => {
            *cap == LineCap::Square || *closed || points.len() > 2
        }
        Op::Segment { cap, .. } => *cap == LineCap::Square,
        Op::StrokeStyled(styled) => {
            styled.style.is_dashed()
                || styled.style.cap() == LineCap::Square
                || styled.closed
                || styled.points.len() != 2
        }
        Op::FillGradient { .. }
        | Op::FillCompoundGradient { .. }
        | Op::FillAreaGradient { .. }
        | Op::RectGradient { .. } => true,
        _ => false,
    })
}

/// How passive revisioned shapes (`El::shape_with_rev`) sample their revision cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PassiveShapeMode {
    /// Main window paint pass: sample the current revision cell and recycle `cached` in place;
    /// `finish_paint_frame` advances `last_painted_rev`.
    #[default]
    Live,
    /// Quiet/speculative idle comparison: hold the last live-painted revision (falling back to the
    /// current cell if never painted) so a pending bump never turns an `Unchanged` frame into `Drawn`.
    Hold,
    /// Off-screen pass (HTML export, subtree capture, drag preview): sample the current revision
    /// cell (reusing `cached` on hit) without evicting a cached `last_painted_rev` entry or
    /// advancing `last_painted_rev`.
    Peek,
}

/// Paint-time [`Shape`] builder (`El::shape_with`, `El::shape_with_rev`, `El::shape_with_live`,
/// `El::live_shape`, `canvas_with`, `canvas_with_live`, `canvas_live`), cached per
/// `(size, scale, rev)` (or `rev` alone for `LiveShape`) so scrolling or unrelated repaints do
/// not re-invoke the closure or re-clone the shape.
type ShapeCacheEntry = (([u32; 3], u64), Rc<Shape>);
type ShapeBuildFn = Box<dyn Fn([f32; 2], f32, Shape) -> Shape>;

enum ShapeSource {
    Static(ShapeBuildFn),
    PassiveRev { rev: Rc<Cell<u64>>, build: ShapeBuildFn },
    LiveRev { rev: crate::LiveRev, build: ShapeBuildFn },
    LiveShape(crate::LiveShape),
}

pub(crate) struct ShapeBuilder {
    pub(crate) link: Option<Box<dyn ShapeLink>>,
    source: ShapeSource,
    /// Last revision observed by a main-window paint pass (`Live` for passive, `Live` or `Hold`
    /// for active).
    last_painted_rev: Cell<Option<u64>>,
    /// Active revision snapshotted once in `begin_paint_frame` so `prepare_cache_layers`,
    /// `keep_begin`, `keep_open`, and `resolve` observe one coherent revision across concurrent
    /// background-thread updates.
    frame_rev: Cell<Option<u64>>,
    /// Exact revision materialized by `resolve` during the current paint/splice pass.
    resolved_rev: Cell<Option<u64>>,
    cached: RefCell<Option<ShapeCacheEntry>>,
}

impl std::fmt::Debug for ShapeBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ShapeBuilder(..)")
    }
}

/// A keyed shape's two poses. Only the in-flight source survives a rebuild.
/// Progress and velocity belong to the scene's ordinary spring track.
pub(crate) trait ShapeMorph: std::any::Any {
    fn spring(&self) -> crate::Spring;
    fn active(&self) -> bool;
    fn sample(&self, t: Option<f32>) -> bool;
    /// None: same goal; Some: initial progress and velocity multiplier for a new goal.
    fn retarget(&self, old: &dyn ShapeMorph, t: f32) -> Option<(f32, f32)>;
}

struct Morph<T, const N: usize> {
    goal: Rc<T>,
    from: RefCell<Option<Rc<T>>>,
    mix: fn(&T, &T, f32) -> T,
    progress: Cell<f32>,
    spring: crate::Spring,
}

impl<T: 'static + PartialEq, const N: usize> ShapeMorph for Morph<T, N> {
    fn spring(&self) -> crate::Spring { self.spring }

    fn active(&self) -> bool { self.from.borrow().is_some() }

    fn sample(&self, t: Option<f32>) -> bool {
        // A bouncing spring may pass through 1 before it settles.
        let landed = t.is_none() && self.from.borrow_mut().take().is_some();
        let progress = t.unwrap_or(1.0);
        self.progress.replace(progress) != progress || landed
    }

    fn retarget(&self, old: &dyn ShapeMorph, t: f32) -> Option<(f32, f32)> {
        let Some(old) = (old as &dyn std::any::Any).downcast_ref::<Self>() else {
            return Some((1.0, 0.0));
        };
        if std::ptr::eq(self, old) { return None; }
        let from = old.from.borrow();
        if self.goal == old.goal {
            self.from.replace(from.clone());
            return None;
        }
        // A reversal traverses exactly the same curve backwards, including its velocity.
        if from.as_ref() == Some(&self.goal) {
            self.from.replace(Some(old.goal.clone()));
            return Some((1.0 - t, -1.0));
        }
        let start = match from.as_ref() {
            Some(a) => Rc::new((old.mix)(a, &old.goal, t)),
            None => old.goal.clone(),
        };
        self.from.replace(Some(start));
        Some((0.0, 0.0))
    }
}

/// Erase the anchor count at the runtime boundary; keep the frames inline and typed
/// inside each link. Sampling a frame does not allocate.
pub(crate) trait ShapeLink {
    fn morph(&self) -> Option<&dyn ShapeMorph>;
    fn update(&self, t: Option<f32>, frame: &mut dyn FnMut(&str) -> Option<[f32; 4]>);
    fn retained_bytes(&self) -> usize;
}

struct Anchors<const N: usize> {
    morph: Option<Rc<dyn ShapeMorph>>,
    keys: [String; N],
    frames: Rc<Cell<Option<[[f32; 4]; N]>>>,
    rev: Rc<Cell<u64>>,
}

impl<const N: usize> ShapeLink for Anchors<N> {
    fn morph(&self) -> Option<&dyn ShapeMorph> { self.morph.as_deref() }

    fn update(&self, t: Option<f32>, frame: &mut dyn FnMut(&str) -> Option<[f32; 4]>) {
        let mut sample = || {
            let mut rects = [[0.0; 4]; N];
            for (rect, key) in rects.iter_mut().zip(&self.keys) {
                *rect = frame(key)?;
            }
            Some(rects)
        };
        let frames = sample();
        let moving = self.morph().is_some_and(|m| m.active() && m.sample(t));
        if self.frames.replace(frames) != frames || moving {
            self.rev.set(self.rev.get().wrapping_add(1));
        }
    }

    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.keys.iter().map(String::capacity).sum::<usize>()
            + 2 * std::mem::size_of::<usize>() + std::mem::size_of_val(self.frames.as_ref())
    }
}

impl ShapeBuilder {
    pub(crate) fn between<const N: usize>(
        keys: [String; N],
        build: impl Fn(Option<[[f32; 4]; N]>, Shape) -> Shape + 'static,
    ) -> Self {
        Self::linked(keys, None, build)
    }

    fn linked<const N: usize>(
        keys: [String; N],
        morph: Option<Rc<dyn ShapeMorph>>,
        build: impl Fn(Option<[[f32; 4]; N]>, Shape) -> Shape + 'static,
    ) -> Self {
        let rev = Rc::new(Cell::new(0));
        let frames = Rc::new(Cell::new(None));
        let sample = frames.clone();
        let mut out = Self::new_rev(rev.clone(), move |_, _, shape| build(sample.get(), shape));
        out.link = Some(Box::new(Anchors { keys, frames, rev, morph }));
        out
    }

    pub(crate) fn between_morph<const N: usize, T: 'static + PartialEq>(
        keys: [String; N],
        goal: T,
        spring: crate::Spring,
        mix: fn(&T, &T, f32) -> T,
        build: impl Fn(Option<[[f32; 4]; N]>, &T, Shape) -> Shape + 'static,
    ) -> Self {
        let pose = Rc::new(Morph::<T, N> {
            goal: Rc::new(goal), from: RefCell::new(None), mix, progress: Cell::new(1.0), spring,
        });
        Self::linked(keys, Some(pose.clone()), move |frames, shape| {
            let from = pose.from.borrow();
            match from.as_ref() {
                None => build(frames, &pose.goal, shape),
                Some(a) => build(frames, &mix(a, &pose.goal, pose.progress.get()), shape),
            }
        })
    }

    fn from_source(source: ShapeSource) -> Self {
        Self {
            source,
            link: None,
            last_painted_rev: Cell::new(None),
            frame_rev: Cell::new(None),
            resolved_rev: Cell::new(None),
            cached: RefCell::new(None),
        }
    }

    pub(crate) fn new(build: impl Fn([f32; 2], f32) -> Shape + 'static) -> Self {
        Self::from_source(ShapeSource::Static(Box::new(move |size, scale, _| build(size, scale))))
    }

    pub(crate) fn new_rev(rev: Rc<Cell<u64>>, build: impl Fn([f32; 2], f32, Shape) -> Shape + 'static) -> Self {
        Self::from_source(ShapeSource::PassiveRev { rev, build: Box::new(build) })
    }

    pub(crate) fn new_live_rev(rev: crate::LiveRev, build: impl Fn([f32; 2], f32, Shape) -> Shape + 'static) -> Self {
        Self::from_source(ShapeSource::LiveRev { rev, build: Box::new(build) })
    }

    pub(crate) fn new_live_shape(shape: crate::LiveShape) -> Self {
        Self::from_source(ShapeSource::LiveShape(shape))
    }

    /// Approximate heap bytes owned by this [`ShapeBuilder`] (cached resolved [`Shape`] and
    /// source storage, excluding the enclosing `Rc` header).
    pub(crate) fn retained_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let mut bytes = std::mem::size_of::<Self>();
        if let Some(link) = &self.link {
            bytes += link.retained_bytes();
        }
        match &self.source {
            ShapeSource::Static(_) | ShapeSource::LiveRev { .. } => {}
            ShapeSource::PassiveRev { .. } => {
                bytes = bytes
                    .saturating_add(rc_hdr)
                    .saturating_add(std::mem::size_of::<Cell<u64>>());
            }
            ShapeSource::LiveShape(live) => {
                bytes = bytes.saturating_add(live.retained_bytes());
            }
        }
        if let Ok(guard) = self.cached.try_borrow()
            && let Some((_, shape)) = guard.as_ref()
        {
            bytes = bytes
                .saturating_add(rc_hdr)
                .saturating_add(std::mem::size_of::<Shape>())
                .saturating_add(shape.retained_bytes());
        }
        bytes
    }

    #[inline]
    pub(crate) fn is_versioned(&self) -> bool {
        !matches!(self.source, ShapeSource::Static(_))
    }

    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        matches!(self.source, ShapeSource::LiveRev { .. } | ShapeSource::LiveShape(_))
    }

    /// Inspects the cached [`Shape`] (if already resolved) without invoking the builder closure,
    /// returning whether it contains unshiftable shape operations.
    #[inline]
    pub(crate) fn cached_has_unshiftable_ops(&self) -> Option<bool> {
        self.cached.borrow().as_ref().map(|(_, sh)| shape_has_unshiftable_ops(sh))
    }

    /// Inspects the cached [`Shape`] (if already resolved) without invoking the builder closure,
    /// returning whether it contains non-quantized / expanded-stroke or gradient triangle ops.
    #[inline]
    pub(crate) fn cached_has_unquantized_ops(&self) -> Option<bool> {
        self.cached.borrow().as_ref().map(|(_, sh)| shape_has_unquantized_op(sh))
    }

    #[inline]
    pub(crate) fn live_source(&self) -> Option<&std::sync::Arc<crate::live::Source>> {
        match &self.source {
            ShapeSource::LiveRev { rev, .. } => Some(&rev.source),
            ShapeSource::LiveShape(shape) => Some(&shape.source),
            ShapeSource::Static(_) | ShapeSource::PassiveRev { .. } => None,
        }
    }

    #[inline]
    pub(crate) fn current_rev(&self) -> u64 {
        match &self.source {
            ShapeSource::Static(_) => 0,
            ShapeSource::PassiveRev { rev, .. } => rev.get(),
            ShapeSource::LiveRev { rev, .. } => rev.get(),
            ShapeSource::LiveShape(shape) => shape.rev(),
        }
    }

    #[inline]
    pub(crate) fn effective_rev(&self, mode: PassiveShapeMode) -> u64 {
        match &self.source {
            ShapeSource::Static(_) => 0,
            ShapeSource::PassiveRev { rev, .. } => match mode {
                PassiveShapeMode::Live => self.frame_rev.get().unwrap_or_else(|| rev.get()),
                PassiveShapeMode::Peek => rev.get(),
                PassiveShapeMode::Hold => self.last_painted_rev.get().unwrap_or_else(|| rev.get()),
            },
            ShapeSource::LiveRev { .. } | ShapeSource::LiveShape(_) => match mode {
                PassiveShapeMode::Peek => self.current_rev(),
                PassiveShapeMode::Live | PassiveShapeMode::Hold => {
                    self.frame_rev.get().unwrap_or_else(|| self.current_rev())
                }
            },
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_dirty(&self) -> bool {
        self.is_versioned() && self.last_painted_rev.get() != Some(self.current_rev())
    }

    #[inline]
    pub(crate) fn frame_rev(&self) -> Option<u64> {
        self.frame_rev.get()
    }

    #[inline]
    pub(crate) fn resolved_rev(&self) -> Option<u64> {
        self.resolved_rev.get()
    }

    #[inline]
    pub(crate) fn begin_paint_frame(&self, mode: PassiveShapeMode) {
        self.resolved_rev.set(None);
        if self.is_active() || (self.is_versioned() && mode == PassiveShapeMode::Live) {
            self.frame_rev.set(Some(self.current_rev()));
        } else {
            self.frame_rev.set(None);
        }
    }

    #[inline]
    pub(crate) fn clear_frame_rev(&self) {
        self.frame_rev.set(None);
        self.resolved_rev.set(None);
    }

    #[inline]
    pub(crate) fn take_resolved_rev(&self) -> Option<u64> {
        self.resolved_rev.take()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn mark_live_painted(&self) {
        if self.is_versioned() {
            let rev = self.resolved_rev.take().unwrap_or_else(|| self.current_rev());
            self.frame_rev.set(None);
            self.last_painted_rev.set(Some(rev));
        }
    }

    #[inline]
    pub(crate) fn mark_live_painted_at(&self, rev: u64) {
        if self.is_versioned() {
            self.frame_rev.set(None);
            self.resolved_rev.set(None);
            self.last_painted_rev.set(Some(rev));
        }
    }

    #[inline]
    pub(crate) fn mark_live_painted_in_frame(&self, mode: PassiveShapeMode) {
        let snapped = self.frame_rev.take();
        let resolved = self.resolved_rev.take();
        match &self.source {
            ShapeSource::Static(_) => {}
            ShapeSource::PassiveRev { .. } => {
                if mode == PassiveShapeMode::Live
                    && let Some(r) = resolved.or(snapped)
                {
                    self.last_painted_rev.set(Some(r));
                }
            }
            ShapeSource::LiveRev { .. } | ShapeSource::LiveShape(_) => {
                if matches!(mode, PassiveShapeMode::Live | PassiveShapeMode::Hold)
                    && let Some(r) = snapped.or(resolved)
                {
                    // Use the frame snapshot so `last_painted_rev` stays aligned with `keep_begin`'s
                    // `own_key` and never swallows a concurrent background-thread bump.
                    self.last_painted_rev.set(Some(r));
                }
            }
        }
    }

    #[inline]
    pub(crate) fn same_for_reuse(a: &Rc<Self>, b: &Rc<Self>) -> bool {
        Rc::ptr_eq(a, b)
            || matches!(
                (&a.source, &b.source),
                (ShapeSource::LiveShape(x), ShapeSource::LiveShape(y))
                    if std::sync::Arc::ptr_eq(&x.source, &y.source)
            )
    }

    /// Carries `last_painted_rev` from `old` when a view rebuild swaps in a fresh builder bound
    /// to the same revision handle (`Rc<Cell<u64>>`, `LiveRev`, or `LiveShape`), returning whether
    /// both builders share that revision source.
    #[inline]
    pub(crate) fn carry_last_painted_from(&self, old: &Self) -> bool {
        let same = match (&self.source, &old.source) {
            (ShapeSource::PassiveRev { rev: a, .. }, ShapeSource::PassiveRev { rev: b, .. }) => Rc::ptr_eq(a, b),
            (ShapeSource::LiveRev { rev: a, .. }, ShapeSource::LiveRev { rev: b, .. }) => {
                std::sync::Arc::ptr_eq(&a.source, &b.source)
            }
            (ShapeSource::LiveShape(a), ShapeSource::LiveShape(b)) => std::sync::Arc::ptr_eq(&a.source, &b.source),
            _ => false,
        };
        if self.last_painted_rev.get().is_none() && same {
            self.last_painted_rev.set(old.last_painted_rev.get());
        }
        same
    }

    #[inline]
    pub(crate) fn sync_carried_painted_rev(&self, local_rev: Option<u64>) {
        self.last_painted_rev.set(local_rev);
    }

    /// Resolves the cached shape for `(size, scale, rev)`. Intentionally does **not** update
    /// `last_painted_rev` so off-screen passes (HTML export, drag preview, subtree snapshots)
    /// never clear the window's pending revision; `finish_paint_frame` / splice are the sole writers.
    pub(crate) fn resolve(&self, size: [f32; 2], scale: f32, mode: PassiveShapeMode) -> Option<Rc<Shape>> {
        let is_live_shape = matches!(self.source, ShapeSource::LiveShape(_));
        let record_resolved = match &self.source {
            ShapeSource::Static(_) => false,
            ShapeSource::PassiveRev { .. } => mode == PassiveShapeMode::Live,
            ShapeSource::LiveRev { .. } | ShapeSource::LiveShape(_) => {
                matches!(mode, PassiveShapeMode::Live | PassiveShapeMode::Hold)
            }
        };
        let geom_key = if is_live_shape { [0; 3] } else { [size[0].to_bits(), size[1].to_bits(), scale.to_bits()] };
        let rev = self.effective_rev(mode);
        let key = (geom_key, rev);
        let (prev, preserve_cached) = {
            let mut cache = self.cached.borrow_mut();
            if is_live_shape
                && mode != PassiveShapeMode::Peek
                && let Some(already) = self.resolved_rev.get()
                && let Some((k, sh)) = cache.as_ref()
                && *k == (geom_key, already)
            {
                return (!sh.is_empty()).then(|| Rc::clone(sh));
            }
            if let Some((k, sh)) = cache.as_ref()
                && *k == key
            {
                if record_resolved {
                    self.resolved_rev.set(Some(rev));
                }
                return (!sh.is_empty()).then(|| Rc::clone(sh));
            }
            // Off-screen Peek must not evict the cached last_painted_rev entry so a subsequent
            // quiet Hold comparison still hits rev's frozen geometry instead of rebuilding live data.
            let preserve = mode == PassiveShapeMode::Peek
                && cache.as_ref().is_some_and(|((_, cached_rev), _)| self.last_painted_rev.get() == Some(*cached_rev));
            if preserve { (None, true) } else { (cache.take(), false) }
        };
        // Borrow is dropped before invoking user closures or locking `LiveShape` (re-entrancy and
        // unwind safe). Recycle both the `Rc` box and `Vec<Op>` allocation when uniquely owned.
        let fill = |mut recycled: Shape| -> (u64, Shape) {
            match &self.source {
                ShapeSource::Static(build)
                | ShapeSource::PassiveRev { build, .. }
                | ShapeSource::LiveRev { build, .. } => (rev, build(size, scale, recycled)),
                ShapeSource::LiveShape(live) => {
                    let actual_rev = live.read_into(&mut recycled);
                    (actual_rev, recycled)
                }
            }
        };
        let (actual_rev, rc) = match prev {
            Some((_, mut prev_rc)) => match Rc::get_mut(&mut prev_rc) {
                Some(sh_mut) => {
                    sh_mut.clear();
                    let recycled = std::mem::take(sh_mut);
                    let (r, built) = fill(recycled);
                    *sh_mut = built;
                    (r, prev_rc)
                }
                None => {
                    drop(prev_rc);
                    let (r, built) = fill(Shape::new());
                    (r, Rc::new(built))
                }
            },
            None => {
                let (r, built) = fill(Shape::new());
                (r, Rc::new(built))
            }
        };
        if record_resolved {
            self.resolved_rev.set(Some(actual_rev));
        }
        let out = (!rc.is_empty()).then(|| Rc::clone(&rc));
        if !preserve_cached {
            *self.cached.borrow_mut() = Some(((geom_key, actual_rev), rc));
        }
        out
    }

    /// Resolves `(size, scale, mode)` into a staged candidate without mutating `cached`,
    /// `resolved_rev`, or `last_painted_rev` so a declined speculative splice leaves `Hold` cache
    /// entries completely untouched.
    pub(crate) fn resolve_staged(
        &self,
        size: [f32; 2],
        scale: f32,
        mode: PassiveShapeMode,
    ) -> (u64, Option<Rc<Shape>>) {
        let is_live_shape = matches!(self.source, ShapeSource::LiveShape(_));
        let geom_key = if is_live_shape { [0; 3] } else { [size[0].to_bits(), size[1].to_bits(), scale.to_bits()] };
        let rev = self.effective_rev(mode);
        let key = (geom_key, rev);
        if let Some((k, sh)) = self.cached.borrow().as_ref()
            && *k == key
        {
            return (rev, (!sh.is_empty()).then(|| Rc::clone(sh)));
        }
        let (actual_rev, built) = match &self.source {
            ShapeSource::Static(build)
            | ShapeSource::PassiveRev { build, .. }
            | ShapeSource::LiveRev { build, .. } => (rev, build(size, scale, Shape::new())),
            ShapeSource::LiveShape(live) => {
                let mut s = Shape::new();
                let r = live.read_into(&mut s);
                (r, s)
            }
        };
        let out = (!built.is_empty()).then(|| Rc::new(built));
        (actual_rev, out)
    }

    /// Publishes an accepted staged candidate from [`Self::resolve_staged`] into `cached` and
    /// advances `last_painted_rev` to `rev`.
    pub(crate) fn commit_staged(
        &self,
        size: [f32; 2],
        scale: f32,
        rev: u64,
        shape: Option<Rc<Shape>>,
    ) {
        let is_live_shape = matches!(self.source, ShapeSource::LiveShape(_));
        let geom_key = if is_live_shape { [0; 3] } else { [size[0].to_bits(), size[1].to_bits(), scale.to_bits()] };
        let rc = shape.unwrap_or_else(|| Rc::new(Shape::new()));
        *self.cached.borrow_mut() = Some(((geom_key, rev), rc));
        self.mark_live_painted_at(rev);
    }
}
