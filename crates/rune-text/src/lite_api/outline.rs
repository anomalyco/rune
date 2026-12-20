//! Inert outline-store and diagram-path ABI stubs implementing `rune_paint::atlas::OutlineSurface`.

use rune_shape::{
    DiagramPathSpec, DiagramPathTransform, PathBackendChoice, PathBudget, PathFallbackReason,
};
use rune_paint::atlas::{OUTLINE_MIN_ROWS, OutlineSurface, QueuedFill};

#[doc(hidden)]
pub use rune_paint::atlas::{OUTLINE_WIDTH as WIDTH, OutlineBacking, OutlineSupport as Support};

pub const MAX_LANES: usize = 8;
pub const DEFAULT_DIAGRAM_CACHE_MAX_ENTRIES: usize = 256;
pub const DEFAULT_DIAGRAM_CACHE_MAX_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_DIAGRAM_MAX_RESIDENTS: usize = 2_048;
pub const DEFAULT_MAX_DIAGRAM_STORE_TEXELS: usize = 131_072;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline {
    pub pen: [f32; 2],
    pub scale: f32,
    pub zoom: f32,
    pub record: u32,
    pub hint: u32,
    pub radius: f32,
    #[doc(hidden)]
    pub coverage: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathEffect {
    PlaceMasks,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Emit {
    #[default]
    Atlas,
    Outline,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiagramBuildStats {
    pub band_count: u32,
    pub total_curves: usize,
    pub max_curves_in_band: usize,
    pub texel_count: usize,
}

#[derive(Clone, Debug, Default)]
pub struct CompiledDiagramPath {
    pub texels: Vec<[u32; 4]>,
    pub bbox: [f32; 4],
    pub stats: DiagramBuildStats,
}

impl CompiledDiagramPath {
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        self.texels.capacity() * std::mem::size_of::<[u32; 4]>()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedAnalyticPath {
    pub record: u32,
    pub bbox: [f32; 4],
    pub scale: f32,
    pub stats: DiagramBuildStats,
}

impl ResolvedAnalyticPath {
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
        let rect = [
            origin[0] + self.bbox[0],
            origin[1] + self.bbox[1],
            self.bbox[2] - self.bbox[0],
            self.bbox[3] - self.bbox[1],
        ];
        (outline, rect)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DiagramPathResolution {
    Analytic(ResolvedAnalyticPath),
    Fallback(PathFallbackReason),
}

impl DiagramPathResolution {
    #[inline]
    pub const fn choice(self) -> PathBackendChoice {
        match self {
            Self::Analytic(_) => PathBackendChoice::AnalyticFill,
            Self::Fallback(reason) => PathBackendChoice::FallbackTriangulated(reason),
        }
    }
}

pub fn compile_diagram_path(
    _spec: &DiagramPathSpec,
    _transform: DiagramPathTransform,
    _budget: &PathBudget,
) -> Result<CompiledDiagramPath, PathFallbackReason> {
    Err(PathFallbackReason::OutlinesUnavailable)
}

pub fn classify_diagram_path(
    _spec: &DiagramPathSpec,
    _transform: DiagramPathTransform,
    _budget: &PathBudget,
    _store: Option<&OutlineStore>,
) -> PathBackendChoice {
    PathBackendChoice::FallbackTriangulated(PathFallbackReason::OutlinesUnavailable)
}

#[derive(Clone, Debug)]
pub struct DiagramPathCache {
    max_entries: usize,
    max_bytes: usize,
    max_residents: usize,
}

impl Default for DiagramPathCache {
    fn default() -> Self {
        Self::new(DEFAULT_DIAGRAM_CACHE_MAX_ENTRIES, DEFAULT_DIAGRAM_CACHE_MAX_BYTES)
    }
}

impl DiagramPathCache {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self { max_entries, max_bytes, max_residents: DEFAULT_DIAGRAM_MAX_RESIDENTS }
    }
    pub fn set_max_residents(&mut self, max_residents: usize) { self.max_residents = max_residents; }
    pub fn set_limits(&mut self, max_entries: usize, max_bytes: usize) {
        self.max_entries = max_entries;
        self.max_bytes = max_bytes;
    }
    pub fn trim_unused(&mut self) {}
    pub fn release(&mut self) {}
    pub fn contains(&self, _spec: &DiagramPathSpec) -> bool { false }
    pub fn insert_compiled(&mut self, _spec: DiagramPathSpec, _compiled: CompiledDiagramPath) -> bool { false }
    #[inline] pub fn len(&self) -> usize { 0 }
    #[inline] pub fn is_empty(&self) -> bool { true }
    #[inline] pub fn resident_len(&self) -> usize { 0 }
    #[inline] pub fn max_residents(&self) -> usize { self.max_residents }
    #[inline] pub fn rejected_len(&self) -> usize { 0 }
    #[inline] pub fn bytes(&self) -> usize { 0 }
    #[inline] pub fn gauge_bytes(&self) -> usize { 0 }
    #[inline] pub fn max_entries(&self) -> usize { self.max_entries }
    #[inline] pub fn max_bytes(&self) -> usize { self.max_bytes }
    #[inline] pub fn hits(&self) -> u64 { 0 }
    #[inline] pub fn misses(&self) -> u64 { 0 }
    #[inline] pub fn evictions(&self) -> u64 { 0 }
    #[inline] pub fn negative_hits(&self) -> u64 { 0 }
}

#[derive(Clone, Debug, Default)]
pub struct RowGroupsScratch;

impl RowGroupsScratch {
    pub fn clear(&mut self) {}
    pub fn len(&self) -> usize { 0 }
    pub fn is_empty(&self) -> bool { true }
    pub fn get(&self, _index: usize) -> Option<&[u32]> { None }
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &[u32]> { std::iter::empty() }
    pub fn sort_by_key<K: Ord>(&mut self, _key: impl FnMut(&[u32]) -> K) {}
    pub fn trim_hysteresis(&mut self, _peak_fills: usize, _peak_groups: usize) {}
    pub fn shrink_to(&mut self, _fills_floor: usize, _groups_floor: usize) {}
    pub fn release(&mut self) {}
    pub fn retained_bytes(&self) -> usize { 0 }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Census {
    pub texels: u64,
    pub integrals: u64,
    pub clear: u64,
    pub solid: u64,
    pub pieces: u64,
    pub row_pieces: u64,
    pub row_sets: u64,
}

pub trait Lanes: Copy {}
impl Lanes for f32 {}

#[derive(Clone, Copy, Debug, Default)]
pub struct Portable;
impl Lanes for Portable {}

#[derive(Clone, Copy, Debug, Default)]
pub struct F8;
impl Lanes for F8 {}

pub type F4 = Portable;

pub fn share_rows_into(_fills: &[QueuedFill], scratch: &mut RowGroupsScratch) {
    scratch.clear();
}

pub fn share_rows(_fills: &[QueuedFill]) -> Vec<Vec<u32>> {
    Vec::new()
}

pub fn fill_shared<L: Lanes>(
    _store: &OutlineStore,
    _fills: &[QueuedFill],
    _group: &[u32],
    _outs: &mut [Vec<u8>],
    _census: Option<&mut Census>,
) {}

pub fn fill_shared_arena<L: Lanes>(
    _store: &OutlineStore,
    _fills: &[QueuedFill],
    group: &[u32],
    bytes: &mut Vec<u8>,
    offsets: &mut Vec<usize>,
    _census: Option<&mut Census>,
) {
    offsets.clear();
    offsets.resize(group.len().saturating_add(1), bytes.len());
}

pub fn coverage(
    _store: &OutlineStore,
    _rec: u32,
    _hint: u32,
    _local: [f32; 2],
    _scale: f32,
    _r: f32,
    _hw: f32,
) -> f32 {
    0.0
}

#[doc(hidden)]
pub struct OutlineStore {
    backing: OutlineBacking,
    support: Support,
    max_diagram_texels: usize,
    diagram_cache: DiagramPathCache,
    texels: Vec<[u32; 4]>,
    generation: u64,
}

impl Default for OutlineStore {
    fn default() -> Self {
        Self {
            backing: OutlineBacking::Cpu,
            support: Support::Unavailable,
            max_diagram_texels: DEFAULT_MAX_DIAGRAM_STORE_TEXELS,
            diagram_cache: DiagramPathCache::default(),
            texels: Vec::new(),
            generation: 0,
        }
    }
}

impl OutlineStore {
    pub const MIN_ROWS: u32 = OUTLINE_MIN_ROWS;

    pub fn backing(&self) -> OutlineBacking { self.backing }
    pub fn set_backing(&mut self, backing: OutlineBacking) -> bool {
        let changed = self.backing != backing;
        self.backing = backing;
        changed
    }
    pub fn has_full_cpu_texels(&self) -> bool { self.backing == OutlineBacking::Cpu }
    pub fn gpu_uploaded_texels(&self) -> usize { 0 }
    pub fn gpu_uploaded_rows(&self) -> u32 { 0 }
    pub fn used_len(&self) -> usize { self.texels.len() }
    pub fn cpu_texel_bytes(&self) -> usize { self.texels.capacity() * std::mem::size_of::<[u32; 4]>() }
    pub fn has_cpu_record(&self, _record: u32, _hint: u32) -> bool { false }
    pub fn drain_dirty_rects(&mut self, _upload: impl FnMut(u32, u32, u32, u32, &[u8])) {}
    pub fn take_dirty(&mut self) -> Option<(u32, &[u8])> { None }
    pub fn invalidate(&mut self) -> bool {
        let had = !self.texels.is_empty();
        self.texels.clear();
        self.generation = self.generation.wrapping_add(1);
        had
    }
    pub fn remaining_texels(&self) -> usize { 0 }
    pub fn has_headroom(&self, _needed_texels: usize, _reserve_texels: usize) -> bool { false }
    pub fn generation(&self) -> u64 { self.generation }
    pub fn diagram_cache(&self) -> &DiagramPathCache { &self.diagram_cache }
    pub fn diagram_cache_mut(&mut self) -> &mut DiagramPathCache { &mut self.diagram_cache }
    pub fn diagram_texels_used(&self) -> usize { 0 }
    pub fn max_diagram_texels(&self) -> usize { self.max_diagram_texels }
    pub fn set_max_diagram_texels(&mut self, limit: usize) { self.max_diagram_texels = limit; }
    pub fn has_diagram_texel_budget(&self, _needed_texels: usize) -> bool { false }
    pub fn resolve_diagram_path(
        &mut self,
        _spec: &DiagramPathSpec,
        _transform: DiagramPathTransform,
        _budget: &PathBudget,
    ) -> DiagramPathResolution {
        DiagramPathResolution::Fallback(PathFallbackReason::OutlinesUnavailable)
    }
    pub fn used_texels(&self) -> &[[u32; 4]] { &self.texels }
    pub fn from_texels(texels: Vec<[u32; 4]>) -> Self {
        Self { texels, ..Self::default() }
    }
    pub fn texel(&self, i: u32) -> [u32; 4] { self.texels.get(i as usize).copied().unwrap_or([0; 4]) }
    pub fn has_records(&self) -> bool { !self.texels.is_empty() }
    pub fn support(&self) -> Support { self.support }
    pub fn set_support(&mut self, support: Support) { self.support = support; }
    pub fn limit_rows(&mut self, _rows: u32) {}
    pub fn rows(&self) -> u32 {
        let len = self.texels.len() as u32;
        if len == 0 { 0 } else { len.div_ceil(WIDTH).max(Self::MIN_ROWS) }
    }
    pub fn cpu_residency_bytes(&self) -> (u64, u64, u64, u64) {
        let cap = self.cpu_texel_bytes() as u64;
        let used = (self.texels.len() * std::mem::size_of::<[u32; 4]>()) as u64;
        (cap, used, 0, cap.saturating_sub(used))
    }
    pub fn has_dirty_texels(&self) -> bool { false }
    pub fn clear_dirty(&mut self) {}
}

impl OutlineSurface for OutlineStore {
    fn backing(&self) -> OutlineBacking { OutlineStore::backing(self) }
    fn set_backing(&mut self, backing: OutlineBacking) -> bool { OutlineStore::set_backing(self, backing) }
    fn has_full_cpu_texels(&self) -> bool { OutlineStore::has_full_cpu_texels(self) }
    fn gpu_uploaded_texels(&self) -> usize { OutlineStore::gpu_uploaded_texels(self) }
    fn gpu_uploaded_rows(&self) -> u32 { OutlineStore::gpu_uploaded_rows(self) }
    fn used_len(&self) -> usize { OutlineStore::used_len(self) }
    fn cpu_texel_bytes(&self) -> usize { OutlineStore::cpu_texel_bytes(self) }
    fn has_records(&self) -> bool { OutlineStore::has_records(self) }
    fn support(&self) -> Support { OutlineStore::support(self) }
    fn set_support(&mut self, support: Support) { OutlineStore::set_support(self, support); }
    fn limit_rows(&mut self, rows: u32) { OutlineStore::limit_rows(self, rows); }
    fn rows(&self) -> u32 { OutlineStore::rows(self) }
    fn has_dirty_texels(&self) -> bool { OutlineStore::has_dirty_texels(self) }
    fn clear_dirty(&mut self) { OutlineStore::clear_dirty(self); }
    fn invalidate(&mut self) -> bool { OutlineStore::invalidate(self) }
    fn drain_dirty_rects(&mut self, upload: &mut dyn FnMut(u32, u32, u32, u32, &[u8])) {
        OutlineStore::drain_dirty_rects(self, upload);
    }
}
