//! Paint-time [`Shape`] builder and revision tracking for `El::shape_with`,
//! `El::shape_with_rev`, `El::shape_with_live`, and `El::live_shape`.
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::shape::{Op, Shape};

/// Returns `true` when `shape` contains operations that cannot be translated bit-exactly by a
/// 1/64-px fractional scroll/pose shift: unboxed window-snapped `Op::Rect` / `Op::RectGradient`,
/// expanded (square-cap, dashed, non-round styled, or translucent multi-segment) strokes,
/// diagram paths, or sliced gradient meshes.
#[doc(hidden)] pub fn shape_has_unshiftable_ops(shape: &Shape) -> bool {
    shape.ops.iter().any(|op| match op {
        Op::Hidden => false,
        Op::Rect { .. } | Op::RectCorners(..) => shape.view_box.is_none(),
        Op::RectGradient { gradient, .. } => {
            shape.view_box.is_none()
                || !match shape.gradient(*gradient).kind() {
                    crate::shape::GradientKind::LinearAngle { .. } => true,
                    crate::shape::GradientKind::Radial { rotation, .. } => rotation.abs() <= 1e-6 && shape.gradient(*gradient).focal().is_none(),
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
                || !(single_open || (styled.color.a >= 0.9995 && round_solid && !styled.style.is_overlap_free()))
        }
        Op::FillCompound { rule, .. } => rule.is_inverse(),
        Op::FillArea { area, .. } => area.rule().is_inverse(),
        Op::Fill { .. } | Op::Tris(..) => false,
        Op::FillDiagram { .. }
        | Op::FillGradient { .. }
        | Op::FillCompoundGradient { .. }
        | Op::FillAreaGradient { .. }
        | Op::BeginGroup { .. }
        | Op::BeginLayer { .. }
        | Op::FillLayer { .. }
        | Op::EndGroup
        | Op::PushClipRect(_)
        | Op::PopClipRect
        | Op::Image(..) => true,
    })
}

/// Returns `true` when `shape` contains operations that can emit non-quantized / expanded-stroke
/// or gradient triangles whose `f32` vertices are not associative under `Instance::translate`.
#[doc(hidden)] pub fn shape_has_unquantized_op(shape: &Shape) -> bool {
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
#[doc(hidden)] pub enum PassiveShapeMode {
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
    // An El shares only the recipe. Flattening mounts a separate link and cache per node.
    LinkSpec(Box<dyn Fn() -> Box<dyn ShapeLink>>),
    Linked(Box<dyn ShapeLink>),
    PassiveRev { rev: Rc<Cell<u64>>, build: ShapeBuildFn },
    LiveRev { rev: crate::LiveRev, build: ShapeBuildFn },
    LiveShape(crate::LiveShape),
}

#[doc(hidden)] pub struct ShapeBuilder {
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
struct Morph<T> {
    goal: Rc<T>,
    from: RefCell<Option<Rc<T>>>,
    mix: fn(&T, &T, f32) -> T,
    progress: Cell<f32>,
    spring: crate::Spring,
}

impl<T: PartialEq> Morph<T> {
    fn sample(&self, t: Option<f32>) -> bool {
        // A bouncing spring may pass through 1 before it settles.
        let landed = t.is_none() && self.from.borrow_mut().take().is_some();
        let progress = t.unwrap_or(1.0);
        self.progress.replace(progress) != progress || landed
    }

    fn retarget(&self, old: &Self, t: Option<f32>) -> Option<(f32, f32)> {
        if std::ptr::eq(self, old) { return None; }
        let from = old.from.borrow();
        if self.goal == old.goal {
            self.from.replace(from.clone());
            return None;
        }
        // A quiet rebuild may carry an unchanged flight, but cannot start a new one.
        let t = t?;
        // A reversal traverses exactly the same curve backwards, including its velocity.
        if from.as_ref() == Some(&self.goal) {
            self.from.replace(Some(old.goal.clone()));
            return Some((1.0 - t, -1.0));
        }
        let start = match from.as_ref() {
            Some(a) if t == 0.0 => a.clone(),
            Some(a) => Rc::new((old.mix)(a, &old.goal, t)),
            None => old.goal.clone(),
        };
        self.from.replace(Some(start));
        Some((0.0, 0.0))
    }
}

/// Erase the anchor count at the runtime boundary; keep the frames inline and typed
/// inside each link. Sampling a frame does not allocate.
#[doc(hidden)] pub trait ShapeLink: std::any::Any {
    /// Carry the last presentation for Peek. A new target returns (progress, velocity sign, spring).
    fn retarget(&self, old: &dyn ShapeLink, t: Option<f32>) -> Option<(f32, f32, crate::Spring)>;
    fn active(&self) -> bool;
    fn sync(&self, t: Option<f32>);
    fn update(&self, frame: &mut dyn FnMut(&str) -> Option<[f32; 4]>);
    fn rev(&self) -> u64;
    fn build(&self, shape: Shape) -> Shape;
    fn retained_bytes(&self) -> usize;
}

type Frames<const N: usize> = Option<[[f32; 4]; N]>;
type DrawLink<T, const N: usize> = dyn Fn(Frames<N>, Option<&T>, Shape) -> Shape;

struct Anchors<T, const N: usize> {
    keys: Rc<[String; N]>,
    build: Rc<DrawLink<T, N>>,
    morph: Option<Morph<T>>,
    frames: Cell<Frames<N>>,
    rev: Cell<u64>,
}

impl<T: 'static + PartialEq, const N: usize> ShapeLink for Anchors<T, N> {
    fn retarget(&self, old: &dyn ShapeLink, t: Option<f32>) -> Option<(f32, f32, crate::Spring)> {
        let old = (old as &dyn std::any::Any).downcast_ref::<Self>()?;
        if self.keys == old.keys { self.frames.set(old.frames.get()); }
        let m = self.morph.as_ref()?;
        let (start, sign) = m.retarget(old.morph.as_ref()?, t)?;
        Some((start, sign, m.spring))
    }

    fn active(&self) -> bool {
        self.morph.as_ref().is_some_and(|m| m.from.borrow().is_some())
    }

    fn sync(&self, t: Option<f32>) {
        if self.morph.as_ref().is_some_and(|m| m.sample(t)) {
            self.rev.set(self.rev.get().wrapping_add(1));
        }
    }

    fn update(&self, frame: &mut dyn FnMut(&str) -> Option<[f32; 4]>) {
        let mut sample = || {
            let mut rects = [[0.0; 4]; N];
            for (rect, key) in rects.iter_mut().zip(self.keys.iter()) {
                *rect = frame(key)?;
            }
            Some(rects)
        };
        let frames = sample();
        if self.frames.replace(frames) != frames {
            self.rev.set(self.rev.get().wrapping_add(1));
        }
    }

    fn rev(&self) -> u64 { self.rev.get() }

    fn build(&self, shape: Shape) -> Shape {
        let frames = self.frames.get();
        if let Some(m) = &self.morph
            && let Some(a) = m.from.borrow().as_ref()
        {
            let t = m.progress.get();
            if t == 0.0 { return (self.build)(frames, Some(a), shape); }
            return (self.build)(frames, Some(&(m.mix)(a, &m.goal, t)), shape);
        }
        (self.build)(frames, None, shape)
    }

    fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of_val(self.keys.as_ref())
            + self.keys.iter().map(String::capacity).sum::<usize>()
    }
}

impl ShapeBuilder {
    #[doc(hidden)] pub fn between<const N: usize>(
        keys: [String; N],
        build: impl Fn(Frames<N>, Shape) -> Shape + 'static,
    ) -> Self {
        Self::linked(keys, || None::<Morph<()>>, move |frames, _, shape| build(frames, shape))
    }

    fn linked<T: 'static + PartialEq, const N: usize>(
        keys: [String; N],
        morph: impl Fn() -> Option<Morph<T>> + 'static,
        build: impl Fn(Frames<N>, Option<&T>, Shape) -> Shape + 'static,
    ) -> Self {
        let keys = Rc::new(keys);
        let build = Rc::new(build);
        Self::from_source(ShapeSource::LinkSpec(Box::new(move || Box::new(Anchors {
            keys: keys.clone(), build: build.clone(), morph: morph(),
            frames: Cell::new(None), rev: Cell::new(0),
        }))))
    }

    #[doc(hidden)] pub fn mount_link(&self) -> Option<Rc<Self>> {
        let ShapeSource::LinkSpec(make) = &self.source else { return None };
        Some(Rc::new(Self::from_source(ShapeSource::Linked(make()))))
    }

    #[doc(hidden)] pub fn link(&self) -> Option<&dyn ShapeLink> {
        match &self.source {
            ShapeSource::Linked(link) => Some(link.as_ref()),
            _ => None,
        }
    }

    #[doc(hidden)] pub fn between_morph<const N: usize, T: 'static + PartialEq>(
        keys: [String; N],
        goal: T,
        spring: crate::Spring,
        mix: fn(&T, &T, f32) -> T,
        build: impl Fn(Frames<N>, Option<&T>, Shape) -> Shape + 'static,
    ) -> Self {
        let goal = Rc::new(goal);
        Self::linked(keys, move || Some(Morph {
            goal: goal.clone(), from: RefCell::new(None), mix, progress: Cell::new(1.0), spring,
        }), build)
    }

    fn from_source(source: ShapeSource) -> Self {
        crate::el::used::mark_vector();
        Self {
            source,
            last_painted_rev: Cell::new(None),
            frame_rev: Cell::new(None),
            resolved_rev: Cell::new(None),
            cached: RefCell::new(None),
        }
    }

    #[doc(hidden)] pub fn new(build: impl Fn([f32; 2], f32) -> Shape + 'static) -> Self {
        Self::from_source(ShapeSource::Static(Box::new(move |size, scale, _| build(size, scale))))
    }

    #[doc(hidden)] pub fn new_rev(rev: Rc<Cell<u64>>, build: impl Fn([f32; 2], f32, Shape) -> Shape + 'static) -> Self {
        Self::from_source(ShapeSource::PassiveRev { rev, build: Box::new(build) })
    }

    #[doc(hidden)] pub fn new_live_rev(rev: crate::LiveRev, build: impl Fn([f32; 2], f32, Shape) -> Shape + 'static) -> Self {
        Self::from_source(ShapeSource::LiveRev { rev, build: Box::new(build) })
    }

    #[doc(hidden)] pub fn new_live_shape(shape: crate::LiveShape) -> Self {
        Self::from_source(ShapeSource::LiveShape(shape))
    }

    /// Approximate heap bytes owned by this [`ShapeBuilder`] (cached resolved [`Shape`] and
    /// source storage, excluding the enclosing `Rc` header).
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        let rc_hdr = 2 * std::mem::size_of::<usize>();
        let mut bytes = std::mem::size_of::<Self>();
        match &self.source {
            ShapeSource::Static(_) | ShapeSource::LinkSpec(_) | ShapeSource::LiveRev { .. } => {}
            ShapeSource::Linked(link) => bytes += link.retained_bytes(),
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
    #[doc(hidden)] pub fn is_versioned(&self) -> bool {
        !matches!(self.source, ShapeSource::Static(_) | ShapeSource::LinkSpec(_))
    }

    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        matches!(self.source, ShapeSource::Linked(_) | ShapeSource::LiveRev { .. } | ShapeSource::LiveShape(_))
    }

    /// Inspects the cached [`Shape`] (if already resolved) without invoking the builder closure,
    /// returning whether it contains unshiftable shape operations.
    #[inline]
    #[doc(hidden)] pub fn cached_has_unshiftable_ops(&self) -> Option<bool> {
        self.cached.borrow().as_ref().map(|(_, sh)| shape_has_unshiftable_ops(sh))
    }

    /// Inspects the cached [`Shape`] (if already resolved) without invoking the builder closure,
    /// returning whether it contains non-quantized / expanded-stroke or gradient triangle ops.
    #[inline]
    #[doc(hidden)] pub fn cached_has_unquantized_ops(&self) -> Option<bool> {
        self.cached.borrow().as_ref().map(|(_, sh)| shape_has_unquantized_op(sh))
    }

    #[inline]
    #[doc(hidden)] pub fn live_source(&self) -> Option<&std::sync::Arc<crate::live::Source>> {
        match &self.source {
            ShapeSource::LiveRev { rev, .. } => Some(&rev.source),
            ShapeSource::LiveShape(shape) => Some(&shape.source),
            _ => None,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn current_rev(&self) -> u64 {
        match &self.source {
            ShapeSource::Static(_) | ShapeSource::LinkSpec(_) => 0,
            ShapeSource::Linked(link) => link.rev(),
            ShapeSource::PassiveRev { rev, .. } => rev.get(),
            ShapeSource::LiveRev { rev, .. } => rev.get(),
            ShapeSource::LiveShape(shape) => shape.rev(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn effective_rev(&self, mode: PassiveShapeMode) -> u64 {
        match &self.source {
            ShapeSource::Static(_) | ShapeSource::LinkSpec(_) => 0,
            ShapeSource::PassiveRev { rev, .. } => match mode {
                PassiveShapeMode::Live => self.frame_rev.get().unwrap_or_else(|| rev.get()),
                PassiveShapeMode::Peek => rev.get(),
                PassiveShapeMode::Hold => self.last_painted_rev.get().unwrap_or_else(|| rev.get()),
            },
            ShapeSource::Linked(_) | ShapeSource::LiveRev { .. } | ShapeSource::LiveShape(_) => match mode {
                PassiveShapeMode::Peek => self.current_rev(),
                PassiveShapeMode::Live | PassiveShapeMode::Hold => {
                    self.frame_rev.get().unwrap_or_else(|| self.current_rev())
                }
            },
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn is_dirty(&self) -> bool {
        self.is_versioned() && self.last_painted_rev.get() != Some(self.current_rev())
    }

    #[inline]
    #[doc(hidden)] pub fn frame_rev(&self) -> Option<u64> {
        self.frame_rev.get()
    }

    #[inline]
    #[doc(hidden)] pub fn resolved_rev(&self) -> Option<u64> {
        self.resolved_rev.get()
    }

    #[inline]
    #[doc(hidden)] pub fn begin_paint_frame(&self, mode: PassiveShapeMode) {
        self.resolved_rev.set(None);
        if self.is_active() || (self.is_versioned() && mode == PassiveShapeMode::Live) {
            self.frame_rev.set(Some(self.current_rev()));
        } else {
            self.frame_rev.set(None);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_frame_rev(&self) {
        self.frame_rev.set(None);
        self.resolved_rev.set(None);
    }

    #[inline]
    #[doc(hidden)] pub fn take_resolved_rev(&self) -> Option<u64> {
        self.resolved_rev.take()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn mark_live_painted(&self) {
        if self.is_versioned() {
            let rev = self.resolved_rev.take().unwrap_or_else(|| self.current_rev());
            self.frame_rev.set(None);
            self.last_painted_rev.set(Some(rev));
        }
    }

    #[inline]
    #[doc(hidden)] pub fn mark_live_painted_at(&self, rev: u64) {
        if self.is_versioned() {
            self.frame_rev.set(None);
            self.resolved_rev.set(None);
            self.last_painted_rev.set(Some(rev));
        }
    }

    #[inline]
    #[doc(hidden)] pub fn mark_live_painted_in_frame(&self, mode: PassiveShapeMode) {
        let snapped = self.frame_rev.take();
        let resolved = self.resolved_rev.take();
        match &self.source {
            ShapeSource::Static(_) | ShapeSource::LinkSpec(_) => {}
            ShapeSource::PassiveRev { .. } => {
                if mode == PassiveShapeMode::Live
                    && let Some(r) = resolved.or(snapped)
                {
                    self.last_painted_rev.set(Some(r));
                }
            }
            ShapeSource::Linked(_) | ShapeSource::LiveRev { .. } | ShapeSource::LiveShape(_) => {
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
    #[doc(hidden)] pub fn same_for_reuse(a: &Rc<Self>, b: &Rc<Self>) -> bool {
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
    #[doc(hidden)] pub fn carry_last_painted_from(&self, old: &Self) -> bool {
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
    #[doc(hidden)] pub fn sync_carried_painted_rev(&self, local_rev: Option<u64>) {
        self.last_painted_rev.set(local_rev);
    }

    /// Resolves the cached shape for `(size, scale, rev)`. Intentionally does **not** update
    /// `last_painted_rev` so off-screen passes (HTML export, drag preview, subtree snapshots)
    /// never clear the window's pending revision; `finish_paint_frame` / splice are the sole writers.
    #[doc(hidden)] pub fn resolve(&self, size: [f32; 2], scale: f32, mode: PassiveShapeMode) -> Option<Rc<Shape>> {
        let is_live_shape = matches!(self.source, ShapeSource::LiveShape(_));
        let record_resolved = match &self.source {
            ShapeSource::Static(_) | ShapeSource::LinkSpec(_) => false,
            ShapeSource::PassiveRev { .. } => mode == PassiveShapeMode::Live,
            ShapeSource::Linked(_) | ShapeSource::LiveRev { .. } | ShapeSource::LiveShape(_) => {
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
        let (actual_rev, rc) = self.build_into(size, scale, rev, prev.map(|(_, rc)| rc));
        if record_resolved {
            self.resolved_rev.set(Some(actual_rev));
        }
        let out = (!rc.is_empty()).then(|| Rc::clone(&rc));
        if !preserve_cached {
            *self.cached.borrow_mut() = Some(((geom_key, actual_rev), rc));
        }
        out
    }

    /// Builds a shape from `self.source`, reusing `spare`'s `Rc` box and `Vec<Op>` capacity in
    /// place via `Rc::get_mut` whenever `spare` is uniquely owned.
    fn build_into(
        &self,
        size: [f32; 2],
        scale: f32,
        rev: u64,
        spare: Option<Rc<Shape>>,
    ) -> (u64, Rc<Shape>) {
        let fill = |mut recycled: Shape| -> (u64, Shape) {
            match &self.source {
                ShapeSource::LinkSpec(_) => unreachable!("linked shapes mount during flatten"),
                ShapeSource::Linked(link) => (rev, link.build(recycled)),
                ShapeSource::Static(build)
                | ShapeSource::PassiveRev { build, .. }
                | ShapeSource::LiveRev { build, .. } => (rev, build(size, scale, recycled)),
                ShapeSource::LiveShape(live) => {
                    let actual_rev = live.read_into(&mut recycled);
                    (actual_rev, recycled)
                }
            }
        };
        match spare {
            Some(mut prev_rc) => match Rc::get_mut(&mut prev_rc) {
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
        }
    }

    /// Resolves `(size, scale, mode)` into a staged candidate without mutating `cached`,
    /// `resolved_rev`, or `last_painted_rev` so a declined speculative splice leaves `Hold` cache
    /// entries completely untouched.
    #[doc(hidden)] pub fn resolve_staged(
        &self,
        size: [f32; 2],
        scale: f32,
        mode: PassiveShapeMode,
    ) -> (u64, Option<Rc<Shape>>) {
        self.resolve_staged_into(size, scale, mode, None)
    }

    /// Like [`Self::resolve_staged`], reusing `spare`'s `Rc` box and `Vec<Op>` capacity in place
    /// when uniquely owned without mutating `cached`.
    #[doc(hidden)] pub fn resolve_staged_into(
        &self,
        size: [f32; 2],
        scale: f32,
        mode: PassiveShapeMode,
        spare: Option<Rc<Shape>>,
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
        let (actual_rev, rc) = self.build_into(size, scale, rev, spare);
        let out = (!rc.is_empty()).then_some(rc);
        (actual_rev, out)
    }

    /// Publishes an accepted staged candidate from [`Self::resolve_staged`] into `cached` and
    /// advances `last_painted_rev` to `rev`.
    #[doc(hidden)] pub fn commit_staged(
        &self,
        size: [f32; 2],
        scale: f32,
        rev: u64,
        shape: Option<Rc<Shape>>,
    ) {
        let _ = self.commit_staged_returning(size, scale, rev, shape);
    }

    /// Like [`Self::commit_staged`], returning the evicted previous `Rc<Shape>` when it is
    /// uniquely owned (`Rc::strong_count == 1` and `Rc::weak_count == 0`) so callers can recycle
    /// its allocation on the next staged resolve.
    #[doc(hidden)] pub fn commit_staged_returning(
        &self,
        size: [f32; 2],
        scale: f32,
        rev: u64,
        shape: Option<Rc<Shape>>,
    ) -> Option<Rc<Shape>> {
        let is_live_shape = matches!(self.source, ShapeSource::LiveShape(_));
        let geom_key = if is_live_shape { [0; 3] } else { [size[0].to_bits(), size[1].to_bits(), scale.to_bits()] };
        let rc = shape.unwrap_or_else(|| Rc::new(Shape::new()));
        let prev = self.cached.borrow_mut().replace(((geom_key, rev), rc));
        self.mark_live_painted_at(rev);
        prev.and_then(|(_, old)| (Rc::strong_count(&old) == 1 && Rc::weak_count(&old) == 0).then_some(old))
    }
}
