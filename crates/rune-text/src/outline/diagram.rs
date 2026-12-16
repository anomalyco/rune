//! Bounded analytic path compilation, sweep-and-prune self-intersection guard, negative rejection
//! cache and LRU geometry cache for opt-in diagram fills drawn through the unmodified Windfoil
//! box-coverage outline ABI.
//!
//! Geometry is keyed solely by [`DiagramPathKey`] (`(fill_rule, contour_hash, tolerance)`), with
//! exact command-slice verification to eliminate hash-collision aliasing. Current-generation
//! [`OutlineStore`] residency is stored separately from the compiled-texel CPU LRU so evicting CPU
//! texels on large (>256-shape) diagrams never drops live `(generation, record)` handles or
//! re-uploads duplicate texels. A small bounded negative cache remembers rejected geometries by
//! 128-bit fingerprint (without retaining caller command buffers) so repaints skip recompilation.

mod entries;

use std::collections::HashMap;
use std::mem::size_of;

use rune_core::shape::{
    DiagramPathKey, DiagramPathSpec, DiagramPathTransform, PathBackendChoice, PathBudget,
    PathCommand, PathFallbackReason,
};

use super::Outline;
use super::build::{DiagramBuildStats, build_bounded_closed};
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

/// Default maximum live current-generation residency handles tracked in [`DiagramPathCache`].
pub const DEFAULT_DIAGRAM_MAX_RESIDENTS: usize = 2_048;

/// Default per-generation ceiling on `[u32; 4]` texels uploaded by diagram paths into
/// [`OutlineStore`] (2 MiB out of the 32 MiB shared glyph outline store).
pub const DEFAULT_MAX_DIAGRAM_STORE_TEXELS: usize = 131_072;

/// Maximum negative/rejected path fingerprints kept to avoid recompiling failing paths per frame.
const MAX_REJECTED_ENTRIES: usize = 256;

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
fn to_outline_yup(cmd: PathCommand) -> rune_svg::Command {
    let pt = |p: [f32; 2]| [p[0], -p[1]].into();
    match cmd {
        PathCommand::MoveTo(p) => rune_svg::Command::MoveTo(pt(p)),
        PathCommand::LineTo(p) => rune_svg::Command::LineTo(pt(p)),
        PathCommand::QuadTo(c, p) => rune_svg::Command::QuadTo(pt(c), pt(p)),
        PathCommand::CubicTo(c1, c2, p) => rune_svg::Command::CurveTo(pt(c1), pt(c2), pt(p)),
        PathCommand::Close => rune_svg::Command::Close,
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
    let cmds = spec.commands().iter().copied().map(to_outline_yup);
    let bounded = build_bounded_closed(cmds, f64::from(spec.tolerance()), scale, budget)?;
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
        if !already_resident {
            let need = compiled.stats.texel_count;
            let cache = s.diagram_cache();
            if !cache.can_cache(spec, &compiled)
                || !cache.can_track_resident(spec)
                || !s.has_diagram_texel_budget(need)
                || !s.has_headroom(need, budget.min_store_headroom_texels)
            {
                return PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlineStoreCapacity);
            }
        }
    }
    PathBackendChoice::AnalyticFill
}

struct CachedEntry {
    key: DiagramPathKey,
    spec: DiagramPathSpec,
    texels: Box<[[u32; 4]]>,
    bbox: [f32; 4],
    stats: DiagramBuildStats,
    last_used: u64,
    /// Accounted logical bytes (`size_of::<CachedEntry>() + texels heap + spec heap`).
    bytes: usize,
    /// Heap payload outside the `entries` vector (`texels heap + spec heap`).
    payload_bytes: usize,
}

/// Current-generation residency handle kept separate from [`CachedEntry`] so evicting CPU
/// compiled texels does not lose the live record handle inside [`OutlineStore`].
struct ResidentRecord {
    generation: u64,
    record: u32,
    bbox: [f32; 4],
    stats: DiagramBuildStats,
    spec: DiagramPathSpec,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct RejectKey {
    path: DiagramPathKey,
    secondary_hash: u64,
    command_len: usize,
}

#[derive(Clone, Copy)]
struct RejectedEntry {
    key: RejectKey,
    reason: PathFallbackReason,
    /// `None` for geometry-intrinsic failures; `Some((max_total, max_band, max_texels))` for
    /// budget-dependent compile failures.
    budget_sig: Option<(usize, usize, usize)>,
    last_used: u64,
}

/// Bounded LRU cache of compiled diagram path records keyed by [`DiagramPathKey`], paired with a
/// separate bounded current-generation residency table and a bounded negative rejection cache.
///
/// Allocates zero heap bytes when empty, tracks live heap bytes through `procwatch::Gauge::heap`,
/// and shrinks table storage with 2× hysteresis on [`Self::trim_unused`].
pub struct DiagramPathCache {
    entries: Vec<CachedEntry>,
    index: HashMap<DiagramPathKey, usize, std::hash::BuildHasherDefault<rune_motion::Fx>>,
    residents: HashMap<DiagramPathKey, ResidentRecord, std::hash::BuildHasherDefault<rune_motion::Fx>>,
    rejected: Vec<RejectedEntry>,
    rejected_index: HashMap<RejectKey, usize, std::hash::BuildHasherDefault<rune_motion::Fx>>,
    bytes: usize,
    payload_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    max_residents: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    negative_hits: u64,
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
            residents: Default::default(),
            rejected: Vec::new(),
            rejected_index: Default::default(),
            bytes: 0,
            payload_bytes: 0,
            max_entries,
            max_bytes,
            max_residents: DEFAULT_DIAGRAM_MAX_RESIDENTS,
            clock: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            negative_hits: 0,
            gauge: procwatch::Lease::empty(&DIAGRAM_PATH_GAUGE),
        }
    }

    #[inline]
    fn sync_gauge(&mut self) {
        let vec_bytes = self.entries.capacity().saturating_mul(size_of::<CachedEntry>());
        let map_bytes = self.index.capacity().saturating_mul(size_of::<(DiagramPathKey, usize)>());
        let res_bytes = self.residents.capacity().saturating_mul(size_of::<(DiagramPathKey, ResidentRecord)>());
        let rej_vec = self.rejected.capacity().saturating_mul(size_of::<RejectedEntry>());
        let rej_map = self.rejected_index.capacity().saturating_mul(size_of::<(RejectKey, usize)>());
        self.gauge.set(
            self.payload_bytes
                .saturating_add(vec_bytes)
                .saturating_add(map_bytes)
                .saturating_add(res_bytes)
                .saturating_add(rej_vec)
                .saturating_add(rej_map),
        );
    }

    #[inline] pub fn len(&self) -> usize { self.entries.len() }
    #[inline] pub fn is_empty(&self) -> bool { self.entries.is_empty() }
    #[inline] pub fn resident_len(&self) -> usize { self.residents.len() }
    #[inline] pub fn max_residents(&self) -> usize { self.max_residents }
    #[inline] pub fn rejected_len(&self) -> usize { self.rejected.len() }
    #[inline] pub fn bytes(&self) -> usize { self.bytes }
    #[inline] pub fn gauge_bytes(&self) -> usize { self.gauge.bytes() }
    #[inline] pub fn max_entries(&self) -> usize { self.max_entries }
    #[inline] pub fn max_bytes(&self) -> usize { self.max_bytes }
    #[inline] pub fn hits(&self) -> u64 { self.hits }
    #[inline] pub fn misses(&self) -> u64 { self.misses }
    #[inline] pub fn evictions(&self) -> u64 { self.evictions }
    #[inline] pub fn negative_hits(&self) -> u64 { self.negative_hits }

    /// Sets the cap on distinct current-generation resident handles tracked simultaneously.
    pub fn set_max_residents(&mut self, max_residents: usize) {
        self.max_residents = max_residents;
        if self.residents.len() > max_residents {
            let drop_count = self.residents.len() - max_residents;
            let keys: Vec<DiagramPathKey> = self.residents.keys().take(drop_count).copied().collect();
            for k in keys {
                self.residents.remove(&k);
            }
            self.sync_gauge();
        }
    }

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
        if self.residents.is_empty() {
            if self.residents.capacity() > 0 {
                self.residents = Default::default();
            }
        } else {
            let res_cap = self.residents.len().saturating_mul(2).max(16);
            if self.residents.capacity() > res_cap {
                self.residents.shrink_to(res_cap);
            }
        }
        if self.rejected.is_empty() {
            if self.rejected.capacity() > 0 || self.rejected_index.capacity() > 0 {
                self.rejected = Vec::new();
                self.rejected_index = Default::default();
            }
        } else {
            let rej_cap = self.rejected.len().saturating_mul(2).max(16);
            if self.rejected.capacity() > rej_cap {
                self.rejected.shrink_to(rej_cap);
            }
            let ridx_cap = self.rejected_index.len().saturating_mul(2).max(16);
            if self.rejected_index.capacity() > ridx_cap {
                self.rejected_index.shrink_to(ridx_cap);
            }
        }
        self.sync_gauge();
    }

    /// Prunes stale residency handles outside `generation`, then runs [`Self::trim_unused`].
    pub(super) fn trim_unused_for(&mut self, generation: u64) {
        self.residents.retain(|_, r| r.generation == generation);
        self.trim_unused();
    }

    /// Drops every cached record, residency handle and negative entry, freeing all backing memory.
    pub fn release(&mut self) {
        self.entries = Vec::new();
        self.index = Default::default();
        self.residents = Default::default();
        self.rejected = Vec::new();
        self.rejected_index = Default::default();
        self.bytes = 0;
        self.payload_bytes = 0;
        self.sync_gauge();
    }
}
