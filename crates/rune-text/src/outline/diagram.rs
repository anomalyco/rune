//! Bounded analytic path compilation, self-intersection guard and LRU geometry cache for opt-in
//! diagram fills drawn through the existing Windfoil box-coverage outline ABI.
//!
//! Geometry is keyed solely by [`DiagramPathKey`] (`(fill_rule, contour_hash, tolerance)`), with
//! exact command-slice verification to eliminate hash-collision aliasing. Paint colour is excluded
//! from compilation and caching, and `OutlineStore` residency is tagged by store generation so an
//! overflow reset transparently re-uploads cached records without recompiling curves.

use std::collections::HashMap;
use std::mem::size_of;

use rune_core::shape::{
    DiagramPathKey, DiagramPathSpec, DiagramPathTransform, PathBackendChoice, PathBudget,
    PathCommand, PathFallbackReason,
};

use super::Outline;
use super::build::{DiagramBuildStats, Quad, build_bounded_closed};
use super::store::{OutlineStore, Support};

#[cfg(test)]
#[path = "diagram_tests.rs"]
mod tests;

static DIAGRAM_PATH_GAUGE: procwatch::Gauge =
    procwatch::Gauge::heap("rune.text.diagram_path_cache");

/// Default maximum compiled diagram path entries retained in [`DiagramPathCache`].
pub const DEFAULT_DIAGRAM_CACHE_MAX_ENTRIES: usize = 256;

/// Default maximum accounted CPU heap bytes retained in [`DiagramPathCache`] (2 MiB).
pub const DEFAULT_DIAGRAM_CACHE_MAX_BYTES: usize = 2 * 1024 * 1024;

/// A compiled, budget-verified analytic outline record ready to upload into [`OutlineStore`].
#[derive(Clone, Debug)]
pub struct CompiledDiagramPath {
    /// Banded quadratic Bézier texels with offsets relative to texel 0 (guaranteed `<= u16::MAX`).
    pub texels: Vec<[u32; 4]>,
    /// Tight ink bounding box in y-up coordinates: `[x0, y0, x1, y1]`.
    pub bbox: [f32; 4],
    /// Band, curve and texel counts verified against the compiling [`PathBudget`].
    pub stats: DiagramBuildStats,
}

impl CompiledDiagramPath {
    /// Heap bytes owned by this compiled texel record.
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.texels.capacity().saturating_mul(size_of::<[u32; 4]>())
    }
}

/// A compiled diagram path currently resident in [`OutlineStore`] for the active frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedAnalyticPath {
    /// Record texel offset inside [`OutlineStore`].
    pub record: u32,
    /// Tight ink bounding box in y-up shape coordinates (`[x0, y0, x1, y1]`).
    pub bbox: [f32; 4],
    /// Uniform device-pixel scale (`device px / shape unit`).
    pub scale: f32,
    /// Verified band and curve statistics.
    pub stats: DiagramBuildStats,
}

impl ResolvedAnalyticPath {
    /// Builds the unmodified Windfoil [`Outline`] instance payload (`hint = 0`, `radius = 0`,
    /// `coverage = 0` box filter) and its 1 px padded device-pixel quad rect at `origin`.
    #[inline]
    pub fn outline_and_rect(self, origin: [f32; 2]) -> (Outline, [f32; 4]) {
        let outline = Outline {
            pen: origin,
            scale: self.scale,
            zoom: 1.0,
            record: self.record,
            hint: 0,
            radius: 0.0,
            coverage: 0,
        };
        let rect = outline.rect(self.bbox);
        (outline, rect)
    }
}

/// Outcome of resolving a [`DiagramPathSpec`] against a [`PathBudget`] and [`OutlineStore`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiagramPathResolution {
    /// Resident analytic curve fill ready to emit as one `KIND_GLYPH` outline instance.
    Analytic(ResolvedAnalyticPath),
    /// Routed before draw to triangulation or raster fallback, with the explicit reason.
    Fallback(PathFallbackReason),
}

impl DiagramPathResolution {
    /// Converts this resolution into the backend choice classifier enum.
    #[inline]
    pub const fn choice(self) -> PathBackendChoice {
        match self {
            Self::Analytic(_) => PathBackendChoice::AnalyticFill,
            Self::Fallback(reason) => PathBackendChoice::FallbackTriangulated(reason),
        }
    }
}

#[inline]
fn to_zeno_yup(cmd: PathCommand) -> zeno::Command {
    let pt = |p: [f32; 2]| [p[0], -p[1]].into();
    match cmd {
        PathCommand::MoveTo(p) => zeno::Command::MoveTo(pt(p)),
        PathCommand::LineTo(p) => zeno::Command::LineTo(pt(p)),
        PathCommand::QuadTo(c, p) => zeno::Command::QuadTo(pt(c), pt(p)),
        PathCommand::CubicTo(c1, c2, p) => zeno::Command::CurveTo(pt(c1), pt(c2), pt(p)),
        PathCommand::Close => zeno::Command::Close,
    }
}

/// Checks `stats` and tight `bbox` at `scale` against `budget`.
#[inline]
pub(super) fn check_compiled_budget(
    stats: DiagramBuildStats,
    bbox: [f32; 4],
    scale: f32,
    budget: &PathBudget,
) -> Result<(), PathFallbackReason> {
    if stats.total_curves > budget.max_total_curves {
        return Err(PathFallbackReason::TotalCurveBudgetExceeded);
    }
    if stats.max_curves_in_band > budget.max_curves_per_band {
        return Err(PathFallbackReason::BandCurveBudgetExceeded);
    }
    if stats.texel_count > budget.effective_max_record_texels() {
        return Err(PathFallbackReason::RecordOffsetOverflow);
    }
    let area_px = DiagramPathSpec::projected_quad_area_px(bbox, scale);
    if !area_px.is_finite()
        || !budget.max_projected_area_px.is_finite()
        || area_px > budget.max_projected_area_px
    {
        return Err(PathFallbackReason::ProjectedAreaBudgetExceeded);
    }
    Ok(())
}

/// Compiles `spec` once `scale` has passed [`DiagramPathSpec::classify_preflight`].
pub(super) fn compile_diagram_path_with_scale(
    spec: &DiagramPathSpec,
    scale: f32,
    budget: &PathBudget,
) -> Result<CompiledDiagramPath, PathFallbackReason> {
    let cmds = spec.commands().iter().copied().map(to_zeno_yup);
    let bounded = build_bounded_closed(cmds, f64::from(spec.tolerance()), budget)?;
    check_compiled_budget(bounded.stats, bounded.built.bbox, scale, budget)?;
    Ok(CompiledDiagramPath {
        texels: bounded.built.texels,
        bbox: bounded.built.bbox,
        stats: bounded.stats,
    })
}

/// Validates and compiles `spec` into a bounded quadratic outline record without mutating any
/// [`OutlineStore`] or cache.
pub fn compile_diagram_path(
    spec: &DiagramPathSpec,
    transform: DiagramPathTransform,
    budget: &PathBudget,
) -> Result<CompiledDiagramPath, PathFallbackReason> {
    let scale = spec.classify_preflight(transform, budget)?;
    compile_diagram_path_with_scale(spec, scale, budget)
}

/// Classifies `spec` under `transform`, `budget` and optional `store` headroom without mutating
/// `store` or issuing a draw.
pub fn classify_diagram_path(
    spec: &DiagramPathSpec,
    transform: DiagramPathTransform,
    budget: &PathBudget,
    store: Option<&OutlineStore>,
) -> PathBackendChoice {
    if let Some(s) = store
        && s.support() == Support::Unavailable
    {
        return PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlinesUnavailable);
    }
    let compiled = match compile_diagram_path(spec, transform, budget) {
        Ok(c) => c,
        Err(reason) => return PathBackendChoice::FallbackTriangulated(reason),
    };
    if let Some(s) = store {
        let already_resident = s.diagram_cache().resident_record(spec, s.generation()).is_some();
        if !already_resident
            && !s.has_headroom(compiled.stats.texel_count, budget.min_store_headroom_texels)
        {
            return PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlineStoreCapacity);
        }
    }
    PathBackendChoice::AnalyticFill
}

struct CachedEntry {
    key: DiagramPathKey,
    spec: DiagramPathSpec,
    texels: Vec<[u32; 4]>,
    bbox: [f32; 4],
    stats: DiagramBuildStats,
    /// `(store_generation, record)` of the last upload into the owning [`OutlineStore`].
    resident: Option<(u64, u32)>,
    last_used: u64,
    /// Accounted logical bytes (`size_of::<CachedEntry>() + texels heap + spec heap`).
    bytes: usize,
    /// Heap payload outside the `entries` vector (`texels heap + spec heap`).
    payload_bytes: usize,
}

/// Bounded LRU cache of compiled diagram path records keyed by [`DiagramPathKey`].
///
/// Allocates zero heap bytes when empty, tracks live heap bytes through `procwatch::Gauge::heap`,
/// and shrinks table storage with 2× hysteresis on [`Self::trim_unused`].
pub struct DiagramPathCache {
    entries: Vec<CachedEntry>,
    index: HashMap<DiagramPathKey, usize, std::hash::BuildHasherDefault<rune_motion::Fx>>,
    bytes: usize,
    payload_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    gauge: procwatch::Lease,
}

impl Default for DiagramPathCache {
    fn default() -> Self {
        Self::new(DEFAULT_DIAGRAM_CACHE_MAX_ENTRIES, DEFAULT_DIAGRAM_CACHE_MAX_BYTES)
    }
}

impl DiagramPathCache {
    /// Creates an empty cache with explicit entry and byte ceilings (0 B allocated initially).
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: Vec::new(),
            index: Default::default(),
            bytes: 0,
            payload_bytes: 0,
            max_entries,
            max_bytes,
            clock: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            gauge: procwatch::Lease::empty(&DIAGRAM_PATH_GAUGE),
        }
    }

    #[inline]
    fn sync_gauge(&mut self) {
        let vec_bytes = self.entries.capacity().saturating_mul(size_of::<CachedEntry>());
        let map_bytes = self.index.capacity().saturating_mul(size_of::<(DiagramPathKey, usize)>());
        self.gauge.set(self.payload_bytes.saturating_add(vec_bytes).saturating_add(map_bytes));
    }

    #[inline] pub fn len(&self) -> usize { self.entries.len() }
    #[inline] pub fn is_empty(&self) -> bool { self.entries.is_empty() }
    #[inline] pub fn bytes(&self) -> usize { self.bytes }
    #[inline] pub fn gauge_bytes(&self) -> usize { self.gauge.bytes() }
    #[inline] pub fn max_entries(&self) -> usize { self.max_entries }
    #[inline] pub fn max_bytes(&self) -> usize { self.max_bytes }
    #[inline] pub fn hits(&self) -> u64 { self.hits }
    #[inline] pub fn misses(&self) -> u64 { self.misses }
    #[inline] pub fn evictions(&self) -> u64 { self.evictions }

    /// Updates entry and byte limits, immediately evicting least-recently-used entries if needed.
    pub fn set_limits(&mut self, max_entries: usize, max_bytes: usize) {
        self.max_entries = max_entries;
        self.max_bytes = max_bytes;
        while !self.entries.is_empty()
            && (self.entries.len() > self.max_entries || self.bytes > self.max_bytes)
        {
            if !self.evict_lru() {
                break;
            }
        }
        self.sync_gauge();
    }

    /// Returns whether `spec` is cached with a matching command slice (without updating LRU).
    pub fn contains(&self, spec: &DiagramPathSpec) -> bool {
        self.index
            .get(&spec.key())
            .and_then(|&idx| self.entries.get(idx))
            .is_some_and(|e| e.spec.commands() == spec.commands())
    }

    /// Returns the resident `OutlineStore` record for `spec` at `generation`, if cached.
    pub(super) fn resident_record(&self, spec: &DiagramPathSpec, generation: u64) -> Option<u32> {
        let &idx = self.index.get(&spec.key())?;
        let entry = self.entries.get(idx)?;
        if entry.spec.commands() != spec.commands() {
            return None;
        }
        match entry.resident {
            Some((epoch, rec)) if epoch == generation => Some(rec),
            _ => None,
        }
    }

    /// Touches and returns mutable access to the matching entry's compiled payload and residency.
    #[allow(clippy::type_complexity)]
    pub(super) fn lookup_mut(
        &mut self,
        spec: &DiagramPathSpec,
    ) -> Option<(&[[u32; 4]], [f32; 4], DiagramBuildStats, &mut Option<(u64, u32)>)> {
        let key = spec.key();
        let &idx = self.index.get(&key)?;
        if self.entries.get(idx).is_none_or(|e| e.spec.commands() != spec.commands()) {
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        self.hits = self.hits.saturating_add(1);
        let entry = &mut self.entries[idx];
        entry.last_used = self.clock;
        Some((entry.texels.as_slice(), entry.bbox, entry.stats, &mut entry.resident))
    }

    #[inline]
    pub(super) fn note_miss(&mut self) {
        self.misses = self.misses.saturating_add(1);
    }

    fn remove_index(&mut self, idx: usize, count_eviction: bool) {
        let removed = self.entries.swap_remove(idx);
        self.index.remove(&removed.key);
        self.bytes = self.bytes.saturating_sub(removed.bytes);
        self.payload_bytes = self.payload_bytes.saturating_sub(removed.payload_bytes);
        if let Some(moved) = self.entries.get(idx) {
            self.index.insert(moved.key, idx);
        }
        if count_eviction {
            self.evictions = self.evictions.saturating_add(1);
        }
    }

    fn evict_lru(&mut self) -> bool {
        let oldest = self
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| e.last_used)
            .map(|(i, _)| i);
        let Some(idx) = oldest else { return false };
        self.remove_index(idx, true);
        true
    }

    /// Inserts a compiled diagram path under `spec.key()`, evicting LRU entries as required.
    /// Returns `false` (leaving caps intact) if this single entry exceeds `max_bytes` or
    /// `max_entries == 0`.
    pub fn insert_compiled(&mut self, spec: DiagramPathSpec, compiled: CompiledDiagramPath) -> bool {
        self.insert_with_residency(spec, compiled, None)
    }

    pub(super) fn insert_with_residency(
        &mut self,
        spec: DiagramPathSpec,
        mut compiled: CompiledDiagramPath,
        resident: Option<(u64, u32)>,
    ) -> bool {
        compiled.texels.shrink_to_fit();
        let payload_bytes = compiled.heap_bytes().saturating_add(spec.heap_bytes());
        let entry_bytes = size_of::<CachedEntry>().saturating_add(payload_bytes);
        if self.max_entries == 0 || entry_bytes > self.max_bytes {
            return false;
        }
        let key = spec.key();
        if let Some(&existing) = self.index.get(&key) {
            self.remove_index(existing, false);
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= self.max_entries
                || self.bytes.saturating_add(entry_bytes) > self.max_bytes)
        {
            if !self.evict_lru() {
                break;
            }
        }
        self.clock = self.clock.wrapping_add(1);
        let idx = self.entries.len();
        self.entries.push(CachedEntry {
            key,
            spec,
            texels: compiled.texels,
            bbox: compiled.bbox,
            stats: compiled.stats,
            resident,
            last_used: self.clock,
            bytes: entry_bytes,
            payload_bytes,
        });
        self.index.insert(key, idx);
        self.bytes = self.bytes.saturating_add(entry_bytes);
        self.payload_bytes = self.payload_bytes.saturating_add(payload_bytes);
        self.sync_gauge();
        true
    }

    /// Shrinks backing buffers with 2× hysteresis, freeing them completely when empty.
    pub fn trim_unused(&mut self) {
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 || self.index.capacity() > 0 {
                self.entries = Vec::new();
                self.index = Default::default();
                self.bytes = 0;
                self.payload_bytes = 0;
            }
        } else {
            let entries_cap = self.entries.len().saturating_mul(2).max(16);
            if self.entries.capacity() > entries_cap {
                self.entries.shrink_to(entries_cap);
            }
            let index_cap = self.index.len().saturating_mul(2).max(16);
            if self.index.capacity() > index_cap {
                self.index.shrink_to(index_cap);
            }
        }
        self.sync_gauge();
    }

    /// Drops every cached record and frees all backing memory.
    pub fn release(&mut self) {
        self.entries = Vec::new();
        self.index = Default::default();
        self.bytes = 0;
        self.payload_bytes = 0;
        self.sync_gauge();
    }
}

struct Seg {
    a: [f64; 2],
    b: [f64; 2],
    bbox: [f64; 4],
    contour: usize,
    index: usize,
}

/// Detects crossing edges, non-adjacent vertex pinches (e.g. hourglasses) and exact 180° retraces
/// across closed quadratic contours. Runs only after curve-count and band budgets pass.
pub(super) fn has_self_intersection(contours: &[Vec<Quad>]) -> bool {
    const MIN_LEN: f64 = 1.0e-9;
    const EPS: f64 = 1.0e-7;
    const CURVE_SUBDIVS: usize = 4;

    let mut segs: Vec<Seg> = Vec::new();
    let mut contour_lens: Vec<usize> = Vec::with_capacity(contours.len());

    let push_seg =
        |segs: &mut Vec<Seg>, contour: usize, count: &mut usize, a: [f64; 2], b: [f64; 2]| {
            if (b[0] - a[0]).hypot(b[1] - a[1]) <= MIN_LEN {
                return;
            }
            let bbox = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
            segs.push(Seg { a, b, bbox, contour, index: *count });
            *count += 1;
        };

    for (ci, contour) in contours.iter().enumerate() {
        let mut count = 0usize;
        for q in contour {
            let mid = [(q[0] + q[4]) * 0.5, (q[1] + q[5]) * 0.5];
            let linear = (q[2] - mid[0]).hypot(q[3] - mid[1]) <= MIN_LEN;
            if linear {
                push_seg(&mut segs, ci, &mut count, [q[0], q[1]], [q[4], q[5]]);
            } else {
                let mut prev = [q[0], q[1]];
                for step in 1..=CURVE_SUBDIVS {
                    let t = step as f64 / CURVE_SUBDIVS as f64;
                    let u = 1.0 - t;
                    let cur = [
                        u * u * q[0] + 2.0 * u * t * q[2] + t * t * q[4],
                        u * u * q[1] + 2.0 * u * t * q[3] + t * t * q[5],
                    ];
                    push_seg(&mut segs, ci, &mut count, prev, cur);
                    prev = cur;
                }
            }
        }
        contour_lens.push(count);
    }

    let n = segs.len();
    for i in 0..n {
        let si = &segs[i];
        let mi = contour_lens[si.contour];
        for sj in &segs[i + 1..n] {
            if si.bbox[2] + EPS < sj.bbox[0]
                || sj.bbox[2] + EPS < si.bbox[0]
                || si.bbox[3] + EPS < sj.bbox[1]
                || sj.bbox[3] + EPS < si.bbox[1]
            {
                continue;
            }
            if si.contour == sj.contour && mi > 1 {
                let adj_fwd = (si.index + 1) % mi == sj.index;
                let adj_rev = (sj.index + 1) % mi == si.index;
                if adj_fwd || adj_rev {
                    let (first, second) = if adj_fwd { (si, sj) } else { (sj, si) };
                    if is_retrace(first.a, first.b, second.b, EPS) {
                        return true;
                    }
                    continue;
                }
            }
            if segments_intersect(si.a, si.b, sj.a, sj.b, EPS) {
                return true;
            }
        }
    }
    false
}

#[inline]
fn cross2(o: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

#[inline]
fn is_retrace(a: [f64; 2], b: [f64; 2], c: [f64; 2], eps: f64) -> bool {
    let (u, v) = ([b[0] - a[0], b[1] - a[1]], [c[0] - b[0], c[1] - b[1]]);
    let prod = u[0].hypot(u[1]) * v[0].hypot(v[1]);
    if prod <= 1.0e-18 {
        return false;
    }
    let cross = (u[0] * v[1] - u[1] * v[0]).abs();
    let dot = u[0] * v[0] + u[1] * v[1];
    cross <= eps * prod && dot < -eps * prod
}

#[inline]
fn point_on_segment(p: [f64; 2], a: [f64; 2], b: [f64; 2], eps: f64) -> bool {
    if p[0] < a[0].min(b[0]) - eps
        || p[0] > a[0].max(b[0]) + eps
        || p[1] < a[1].min(b[1]) - eps
        || p[1] > a[1].max(b[1]) + eps
    {
        return false;
    }
    let len = (b[0] - a[0]).hypot(b[1] - a[1]);
    if len <= eps {
        (p[0] - a[0]).hypot(p[1] - a[1]) <= eps
    } else {
        cross2(a, b, p).abs() <= eps * len
    }
}

fn segments_intersect(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2], eps: f64) -> bool {
    let (tab, tcd) = (eps * (b[0] - a[0]).hypot(b[1] - a[1]), eps * (d[0] - c[0]).hypot(d[1] - c[1]));
    let (o1, o2) = (cross2(a, b, c), cross2(a, b, d));
    let (o3, o4) = (cross2(c, d, a), cross2(c, d, b));
    if ((o1 > tab && o2 < -tab) || (o1 < -tab && o2 > tab))
        && ((o3 > tcd && o4 < -tcd) || (o3 < -tcd && o4 > tcd))
    {
        return true;
    }
    point_on_segment(c, a, b, eps)
        || point_on_segment(d, a, b, eps)
        || point_on_segment(a, c, d, eps)
        || point_on_segment(b, c, d, eps)
}
