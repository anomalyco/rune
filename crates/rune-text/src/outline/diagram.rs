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

#[inline]
fn canonical_bits(v: f32) -> u32 {
    if v == 0.0 { 0 } else if v.is_nan() { f32::NAN.to_bits() } else { v.to_bits() }
}

/// Independent 64-bit FNV-1a digest over `spec.commands()` so the negative cache identifies
/// rejected paths by 128-bit fingerprint without retaining large caller command buffers.
fn reject_key(spec: &DiagramPathSpec) -> RejectKey {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = OFFSET;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(PRIME);
        }
    };
    let mix_pt = |h: &mut u64, p: [f32; 2]| {
        mix(h, &canonical_bits(p[0]).to_le_bytes());
        mix(h, &canonical_bits(p[1]).to_le_bytes());
    };
    let cmds = spec.commands();
    mix(&mut h, &(cmds.len() as u64).to_le_bytes());
    for &cmd in cmds {
        match cmd {
            PathCommand::MoveTo(p) => { mix(&mut h, &[1]); mix_pt(&mut h, p); }
            PathCommand::LineTo(p) => { mix(&mut h, &[2]); mix_pt(&mut h, p); }
            PathCommand::QuadTo(c, p) => { mix(&mut h, &[3]); mix_pt(&mut h, c); mix_pt(&mut h, p); }
            PathCommand::CubicTo(c1, c2, p) => {
                mix(&mut h, &[4]);
                mix_pt(&mut h, c1);
                mix_pt(&mut h, c2);
                mix_pt(&mut h, p);
            }
            PathCommand::Close => mix(&mut h, &[5]),
        }
    }
    RejectKey { path: spec.key(), secondary_hash: h, command_len: cmds.len() }
}

fn cacheable_reject_sig(reason: PathFallbackReason, budget: &PathBudget) -> Option<Option<(usize, usize, usize)>> {
    match reason {
        PathFallbackReason::EmptyPath
        | PathFallbackReason::NonFiniteGeometry
        | PathFallbackReason::OpenContour
        | PathFallbackReason::SelfIntersecting => Some(None),
        PathFallbackReason::TotalCurveBudgetExceeded
        | PathFallbackReason::BandCurveBudgetExceeded
        | PathFallbackReason::RecordOffsetOverflow => Some(Some((
            budget.max_total_curves,
            budget.max_curves_per_band,
            budget.effective_max_record_texels(),
        ))),
        _ => None,
    }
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

    /// Returns whether `spec` is cached with a matching command slice (without updating LRU).
    pub fn contains(&self, spec: &DiagramPathSpec) -> bool {
        self.index
            .get(&spec.key())
            .and_then(|&idx| self.entries.get(idx))
            .is_some_and(|e| e.spec.commands() == spec.commands())
    }

    #[inline]
    fn entry_byte_sizes(spec: &DiagramPathSpec, compiled: &CompiledDiagramPath) -> (usize, usize) {
        let payload_bytes = compiled.heap_bytes().saturating_add(spec.heap_bytes());
        let entry_bytes = size_of::<CachedEntry>().saturating_add(payload_bytes);
        (entry_bytes, payload_bytes)
    }

    /// Whether `compiled` can fit inside the cache's entry and byte caps (checked **before**
    /// uploading texels into [`OutlineStore`] so uncacheable paths never leave orphaned texels).
    #[inline]
    pub(super) fn can_cache(&self, spec: &DiagramPathSpec, compiled: &CompiledDiagramPath) -> bool {
        if self.max_entries == 0 {
            return false;
        }
        let (entry_bytes, _) = Self::entry_byte_sizes(spec, compiled);
        entry_bytes <= self.max_bytes
    }

    /// Whether a new current-generation resident handle for `spec` fits under `max_residents`.
    #[inline]
    pub(super) fn can_track_resident(&self, spec: &DiagramPathSpec) -> bool {
        self.max_residents > 0
            && (self.residents.len() < self.max_residents || self.residents.contains_key(&spec.key()))
    }

    /// Returns the resident `OutlineStore` record for `spec` at `generation`, if tracked.
    pub(super) fn resident_record(&self, spec: &DiagramPathSpec, generation: u64) -> Option<u32> {
        let res = self.residents.get(&spec.key())?;
        (res.generation == generation && res.spec.commands() == spec.commands()).then_some(res.record)
    }

    /// Looks up a live current-generation resident handle (survives CPU LRU eviction) and touches
    /// the compiled LRU entry if it is still cached.
    pub(super) fn lookup_resident(
        &mut self,
        spec: &DiagramPathSpec,
        generation: u64,
    ) -> Option<(u32, [f32; 4], DiagramBuildStats)> {
        let key = spec.key();
        let res = self.residents.get(&key)?;
        if res.generation != generation || res.spec.commands() != spec.commands() {
            return None;
        }
        let out = (res.record, res.bbox, res.stats);
        self.clock = self.clock.wrapping_add(1);
        self.hits = self.hits.saturating_add(1);
        if let Some(&idx) = self.index.get(&key)
            && let Some(entry) = self.entries.get_mut(idx)
            && entry.spec.commands() == spec.commands()
        {
            entry.last_used = self.clock;
        }
        Some(out)
    }

    /// Records a newly uploaded current-generation handle inside `residents`.
    pub(super) fn record_resident(
        &mut self,
        spec: DiagramPathSpec,
        generation: u64,
        record: u32,
        bbox: [f32; 4],
        stats: DiagramBuildStats,
    ) {
        if self.can_track_resident(&spec) {
            let key = spec.key();
            self.residents.insert(key, ResidentRecord { generation, record, bbox, stats, spec });
            self.sync_gauge();
        }
    }

    /// Clears current-generation residency handles when [`OutlineStore`] resets its texels.
    pub(super) fn clear_residents(&mut self) {
        if !self.residents.is_empty() {
            self.residents.clear();
            self.sync_gauge();
        }
    }

    /// Looks up a previously cached rejection matching `spec` and `budget`.
    pub(super) fn lookup_rejected(
        &mut self,
        spec: &DiagramPathSpec,
        budget: &PathBudget,
    ) -> Option<PathFallbackReason> {
        if self.rejected.is_empty() {
            return None;
        }
        let key = reject_key(spec);
        let &idx = self.rejected_index.get(&key)?;
        let sig = (
            budget.max_total_curves,
            budget.max_curves_per_band,
            budget.effective_max_record_texels(),
        );
        let entry = self.rejected.get_mut(idx)?;
        if entry.budget_sig.is_none() || entry.budget_sig == Some(sig) {
            self.clock = self.clock.wrapping_add(1);
            entry.last_used = self.clock;
            self.negative_hits = self.negative_hits.saturating_add(1);
            return Some(entry.reason);
        }
        None
    }

    /// Records a compile-time rejection by 128-bit fingerprint (capped at [`MAX_REJECTED_ENTRIES`]).
    pub(super) fn insert_rejected(
        &mut self,
        spec: &DiagramPathSpec,
        reason: PathFallbackReason,
        budget: &PathBudget,
    ) {
        let Some(budget_sig) = cacheable_reject_sig(reason, budget) else {
            return;
        };
        let key = reject_key(spec);
        self.clock = self.clock.wrapping_add(1);
        if let Some(&idx) = self.rejected_index.get(&key) {
            self.rejected[idx] = RejectedEntry { key, reason, budget_sig, last_used: self.clock };
            return;
        }
        if self.rejected.len() >= MAX_REJECTED_ENTRIES
            && let Some(oldest) = self
                .rejected
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
        {
            let removed = self.rejected.swap_remove(oldest);
            self.rejected_index.remove(&removed.key);
            if let Some(moved) = self.rejected.get(oldest) {
                self.rejected_index.insert(moved.key, oldest);
            }
        }
        let idx = self.rejected.len();
        self.rejected.push(RejectedEntry { key, reason, budget_sig, last_used: self.clock });
        self.rejected_index.insert(key, idx);
        self.sync_gauge();
    }

    fn clear_rejected_for(&mut self, spec: &DiagramPathSpec) {
        if self.rejected.is_empty() {
            return;
        }
        let key = reject_key(spec);
        if let Some(idx) = self.rejected_index.remove(&key) {
            self.rejected.swap_remove(idx);
            if let Some(moved) = self.rejected.get(idx) {
                self.rejected_index.insert(moved.key, idx);
            }
        }
    }

    /// Touches and returns the compiled CPU texels for `spec` (used to re-upload after a store reset).
    pub(super) fn lookup_compiled(
        &mut self,
        spec: &DiagramPathSpec,
    ) -> Option<(&[[u32; 4]], [f32; 4], DiagramBuildStats)> {
        let key = spec.key();
        let &idx = self.index.get(&key)?;
        if self.entries.get(idx).is_none_or(|e| e.spec.commands() != spec.commands()) {
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        self.hits = self.hits.saturating_add(1);
        let entry = &mut self.entries[idx];
        entry.last_used = self.clock;
        Some((entry.texels.as_ref(), entry.bbox, entry.stats))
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
    pub fn insert_compiled(&mut self, spec: DiagramPathSpec, mut compiled: CompiledDiagramPath) -> bool {
        compiled.texels.shrink_to_fit();
        let (entry_bytes, payload_bytes) = Self::entry_byte_sizes(&spec, &compiled);
        if self.max_entries == 0 || entry_bytes > self.max_bytes {
            return false;
        }
        self.clear_rejected_for(&spec);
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
            texels: compiled.texels.into_boxed_slice(),
            bbox: compiled.bbox,
            stats: compiled.stats,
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

    /// Inserts a compiled record into both the CPU LRU and the current-generation residency table.
    pub(super) fn insert_compiled_and_resident(
        &mut self,
        spec: DiagramPathSpec,
        compiled: CompiledDiagramPath,
        generation: u64,
        record: u32,
    ) {
        let (bbox, stats) = (compiled.bbox, compiled.stats);
        let inserted = self.insert_compiled(spec.clone(), compiled);
        debug_assert!(inserted, "caller verified can_cache before uploading");
        self.record_resident(spec, generation, record, bbox, stats);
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

