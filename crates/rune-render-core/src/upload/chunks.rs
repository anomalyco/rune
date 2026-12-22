//! Persistent per-chunk GPU vertex-buffer arena (`ChunkArena`) and [`DrawChunkRef`].
//!
//! Lazily boxed inside [`super::Uploads`] (`0 B` heap and `0 B` VRAM when unused or disabled in
//! tests). Each eligible content-local draw chunk keeps a persistent bucketed
//! slice inside a dedicated [`GrowBuffer`] along with cached per-chunk [`RunKind`] and
//! [`BatchBind`] tables. On a pure-scroll frame where every chunk's `(revision, len, epoch)`
//! matches, `Renderer::prepare_chunks` skips instance hashing, reclassification, batching, and
//! staging writes (`0 B` of `Instance` data uploaded) and updates only the changed `48 B`
//! `SpatialNode` slots.

#![forbid(unsafe_code)]

use std::mem::size_of;
use std::ops::Range;

use rune_core::fx::FxHashMap;
use rune_staging::GrowBuffer;

use crate::{BatchBind, Instance, Kind, NO_CLIP, RunKind};

pub(crate) mod compact;
mod layout;
mod prepare;

use compact::{ChunkCompactArena, ChunkCompactSlot, RangePool};

/// Minimum per-chunk slice capacity in instances (`16 × 128 B = 2 KiB`).
pub const MIN_CHUNK_CAP: u32 = 16;
/// Upper bound (in instances) for power-of-two capacity bucketing before `+25%` / `512`-aligned
/// growth.
pub const POW2_BUCKET_MAX: u32 = 1_024;
/// Alignment quantum (in instances) above [`POW2_BUCKET_MAX`].
pub const LARGE_BUCKET_ALIGN: u32 = 512;
/// Initial GPU [`GrowBuffer`] capacity in instances (`256 × 128 B = 32 KiB`).
pub const INITIAL_CHUNK_CAP: usize = 256;
/// Frames an unreferenced chunk survives before eviction under normal capacity.
pub const STALE_EVICT_FRAMES: u64 = 60;
/// Frames an unreferenced chunk survives before eviction once `total_cap` exceeds
/// [`EVICT_BUDGET_CAP`].
pub const BUDGET_EVICT_FRAMES: u64 = 4;
/// Minimum `total_cap` (`8,192 × 128 B = 1 MiB`) required before fragment compaction triggers.
pub const COMPACT_MIN_CAP: u32 = 8_192;
/// Soft `total_cap` budget (`65,536 × 128 B = 8 MiB`) that tightens stale-chunk eviction.
pub const EVICT_BUDGET_CAP: u32 = 65_536;
/// Instances grouped into one cached content-local bounding box inside [`ChunkSlot::block_bounds`]
/// (`64 × 128 B = 8 KiB` of GPU instance data per `LocalBounds` entry).
#[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
pub(crate) const CHUNK_BOUNDS_BLOCK: usize = 64;
/// IEEE-754 `f32` exponent limit matching WGSL `clip_finite`, `quad_finite`, and `sp_off_finite`
/// (`(bits & 0x7F80_0000) < 0x7100_0000`, i.e. finite and `|v| < 2^99`).
pub(crate) const SHADER_FINITE_EXP_LIMIT: u32 = 0x7100_0000;
/// Maximum content-local coordinate/extent magnitude (`2^22 = 4,194,304 px`, where `f32` ULP
/// reaches `0.5 px`). Larger inputs can collapse to zero extent in `f32` `Instance::quad_bounds`
/// while `rect_fast.wgsl` translates by `SpatialNode::offset` first and recovers a non-empty quad,
/// so they fail closed to [`LocalBounds::Unbounded`].
#[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
pub(crate) const MAX_SAFE_LOCAL_COORD: f32 = 4_194_304.0;
/// Clip-edge magnitude at or above which `rect_fast.wgsl` leaves `Instance::clip` unshifted by
/// `SpatialNode::offset`, matching [`NO_CLIP`] (`±1e6`).
const INSTANCE_OPEN_CLIP_EDGE: f32 = 1.0e6;

/// Returns `true` when `v` is finite with `|v| < 2^99`, matching the vertex shaders' bit check.
#[inline]
pub(crate) const fn shader_f32_finite(v: f32) -> bool {
    (v.to_bits() & 0x7F80_0000) < SHADER_FINITE_EXP_LIMIT
}

#[inline]
fn rect_shader_finite(r: [f32; 4]) -> bool {
    r.iter().all(|&v| shader_f32_finite(v))
}

#[inline]
fn rect_within_safe_local(r: [f32; 4]) -> bool {
    r.iter()
        .all(|&v| v.is_finite() && v.abs() <= MAX_SAFE_LOCAL_COORD)
}

/// Cached content-local bounding box for a chunk or [`CHUNK_BOUNDS_BLOCK`]-instance sub-block.
///
/// Coordinates are `[x0, y0, x1, y1]` in content-local pixels (before applying
/// [`crate::SpatialNode`]) and satisfy [`shader_f32_finite`] with `x0 < x1 && y0 < y1` when
/// [`Self::Bounded`]. Unpopulated slots, mixed `spatial_id`s, unknown or ineligible [`Kind`]s,
/// negative-extent rotated glyphs, and non-finite or `>= 2^99` coordinates collapse to
/// [`Self::Unbounded`] so draw-time culling fails closed.
#[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum LocalBounds {
    /// No instance in the range can rasterize any pixel.
    Empty,
    /// Every instance in the range shares `spatial_id` and every rasterizable instance lies within
    /// `rect` (`[x0, y0, x1, y1]`).
    Bounded { spatial_id: u16, rect: [f32; 4] },
    /// Cannot prove a tight single-`SpatialNode` bound; draw-time culling must not skip it.
    #[default]
    Unbounded,
}

#[derive(Clone, Copy)]
enum InstBounds {
    Empty,
    Rect([f32; 4]),
    Unbounded,
}

#[inline]
fn compute_instance_bounds(inst: &Instance) -> InstBounds {
    let Some(kind) = inst.kind() else {
        return InstBounds::Unbounded;
    };
    match kind {
        Kind::Rect
        | Kind::Shadow
        | Kind::Glyph
        | Kind::Inset
        | Kind::Gradient
        | Kind::Segment
        | Kind::Triangle
        | Kind::Image
        | Kind::Dashed
        | Kind::Radial => {}
        Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur => {
            return InstBounds::Unbounded;
        }
    }
    if !rect_within_safe_local(inst.rect) || !rect_shader_finite(inst.clip) {
        return InstBounds::Unbounded;
    }
    let rotated_glyph = kind == Kind::Glyph && inst.params[0] != 0.0;
    if rotated_glyph
        && (!shader_f32_finite(inst.params[0]) || inst.rect[2] < 0.0 || inst.rect[3] < 0.0)
    {
        return InstBounds::Unbounded;
    }
    let Some([mut x0, mut y0, mut x1, mut y1]) = inst.quad_bounds() else {
        return InstBounds::Unbounded;
    };
    if !rect_within_safe_local([x0, y0, x1, y1]) {
        return InstBounds::Unbounded;
    }
    if x1 <= x0 || y1 <= y0 {
        // `rect_fast.wgsl` translates by `SpatialNode::offset` before forming `lo + size`, so a
        // `Kind::Rect` whose `f32` sum collapsed in local space (or via a band clamp) can recover
        // a non-empty quad after translation. Fail closed unless the `f64` extent is non-positive.
        if kind == Kind::Rect {
            if inst.uv[2] < 0.0 || !inst.params[2].is_finite() {
                return InstBounds::Unbounded;
            }
            let grow = 1.0 + f64::from(inst.params[2]) * 2.0;
            if f64::from(inst.rect[2]) + 2.0 * grow > 0.0
                && f64::from(inst.rect[3]) + 2.0 * grow > 0.0
            {
                return InstBounds::Unbounded;
            }
        }
        return InstBounds::Empty;
    }
    if rotated_glyph {
        // Match `Instance::pixel_bounds`'s 1 px CPU/GPU trig rounding margin.
        x0 -= 1.0;
        y0 -= 1.0;
        x1 += 1.0;
        y1 += 1.0;
        if !rect_within_safe_local([x0, y0, x1, y1]) {
            return InstBounds::Unbounded;
        }
    }
    let c = inst.clip;
    if c != NO_CLIP {
        let x0_local = c[0].abs() < INSTANCE_OPEN_CLIP_EDGE;
        let y0_local = c[1].abs() < INSTANCE_OPEN_CLIP_EDGE;
        let x1_local = c[2].abs() < INSTANCE_OPEN_CLIP_EDGE;
        let y1_local = c[3].abs() < INSTANCE_OPEN_CLIP_EDGE;
        if (x0_local && x1_local && c[2] <= c[0]) || (y0_local && y1_local && c[3] <= c[1]) {
            return InstBounds::Empty;
        }
        if x0_local {
            x0 = x0.max(c[0] - 1.0);
        }
        if y0_local {
            y0 = y0.max(c[1] - 1.0);
        }
        if x1_local {
            x1 = x1.min(c[2] + 1.0);
        }
        if y1_local {
            y1 = y1.min(c[3] + 1.0);
        }
        if x1 <= x0 || y1 <= y0 {
            return InstBounds::Empty;
        }
    }
    InstBounds::Rect([x0, y0, x1, y1])
}

#[inline]
fn union_rect(acc: Option<[f32; 4]>, r: [f32; 4]) -> [f32; 4] {
    match acc {
        Some(a) => [
            a[0].min(r[0]),
            a[1].min(r[1]),
            a[2].max(r[2]),
            a[3].max(r[3]),
        ],
        None => r,
    }
}

fn compute_block_bounds(block: &[Instance]) -> LocalBounds {
    let Some(first) = block.first() else {
        return LocalBounds::Empty;
    };
    let sid = first.spatial_id();
    let mut acc = None;
    for inst in block {
        if inst.spatial_id() != sid {
            return LocalBounds::Unbounded;
        }
        match compute_instance_bounds(inst) {
            InstBounds::Unbounded => return LocalBounds::Unbounded,
            InstBounds::Empty => {}
            InstBounds::Rect(r) => acc = Some(union_rect(acc, r)),
        }
    }
    match acc {
        Some(rect) => LocalBounds::Bounded {
            spatial_id: sid,
            rect,
        },
        None => LocalBounds::Empty,
    }
}

/// Computes the summary [`LocalBounds`] for `instances` and, when `instances.len()` exceeds
/// [`CHUNK_BOUNDS_BLOCK`], populates `block_bounds` with one entry per 64-instance sub-block
/// (leaving `block_bounds` empty with zero allocation for smaller chunks).
pub(crate) fn compute_chunk_bounds(
    instances: &[Instance],
    block_bounds: &mut Vec<LocalBounds>,
) -> LocalBounds {
    block_bounds.clear();
    let Some(first) = instances.first() else {
        if block_bounds.capacity() > 0 {
            block_bounds.shrink_to_fit();
        }
        return LocalBounds::Empty;
    };
    if instances.len() <= CHUNK_BOUNDS_BLOCK {
        if block_bounds.capacity() > 0 {
            block_bounds.shrink_to_fit();
        }
        return compute_block_bounds(instances);
    }
    let first_sid = first.spatial_id();
    let mut uniform_sid = true;
    let mut any_unbounded = false;
    let mut acc = None;
    block_bounds.reserve(instances.len().div_ceil(CHUNK_BOUNDS_BLOCK));
    for block in instances.chunks(CHUNK_BOUNDS_BLOCK) {
        if block[0].spatial_id() != first_sid {
            uniform_sid = false;
        }
        let bb = compute_block_bounds(block);
        block_bounds.push(bb);
        match bb {
            LocalBounds::Empty => {}
            LocalBounds::Bounded { spatial_id, rect } => {
                if spatial_id != first_sid {
                    uniform_sid = false;
                }
                acc = Some(union_rect(acc, rect));
            }
            LocalBounds::Unbounded => any_unbounded = true,
        }
    }
    if any_unbounded {
        return LocalBounds::Unbounded;
    }
    let Some(rect) = acc else {
        return LocalBounds::Empty;
    };
    if !uniform_sid {
        return LocalBounds::Unbounded;
    }
    LocalBounds::Bounded {
        spatial_id: first_sid,
        rect,
    }
}

/// Borrowed input slice for one content-local draw chunk submitted to
/// [`crate::Renderer::prepare_chunks`].
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct DrawChunkRef<'a> {
    pub chunk_id: u64,
    pub revision: u64,
    pub spatial_id: u16,
    pub instances: &'a [Instance],
}

/// Persistent GPU slice and cached draw-batch metadata owned by one chunk in [`ChunkArena`].
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ChunkSlot {
    pub offset: u32,
    pub len: u32,
    pub cap: u32,
    pub revision: u64,
    pub last_used_frame: u64,
    pub(crate) epoch: u64,
    pub(crate) kinds: Vec<RunKind>,
    pub(crate) batches: Vec<(Range<u32>, BatchBind)>,
    #[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
    pub(crate) bounds: LocalBounds,
    pub(crate) block_bounds: Vec<LocalBounds>,
    pub(crate) compact_flags: u8,
    pub(crate) compact: Option<Box<ChunkCompactSlot>>,
}

impl ChunkSlot {
    #[inline]
    pub(super) fn empty(
        offset: u32,
        len: u32,
        cap: u32,
        revision: u64,
        last_used_frame: u64,
        epoch: u64,
    ) -> Self {
        Self {
            offset,
            len,
            cap,
            revision,
            last_used_frame,
            epoch,
            kinds: Vec::new(),
            batches: Vec::new(),
            bounds: LocalBounds::Unbounded,
            block_bounds: Vec::new(),
            compact_flags: 0,
            compact: None,
        }
    }

    /// Number of non-compacted `128 B` wide instances packed into `ChunkArena::buffer`.
    #[inline]
    pub(crate) fn wide_len(&self) -> u32 {
        self.len.saturating_sub(self.compact_glyph_len())
    }

    #[inline]
    pub(crate) fn compact_glyph_len(&self) -> u32 {
        self.compact.as_deref().map_or(0, |c| c.glyph_len)
    }

    #[inline]
    pub(crate) fn compact_style_blocks(&self) -> u32 {
        self.compact.as_deref().map_or(0, |c| c.style_blocks)
    }

    #[inline]
    pub(crate) fn has_compact_lcd(&self) -> bool {
        self.compact.as_deref().is_some_and(|c| c.has_lcd)
    }
}

/// Ordered active chunk drawn by `Renderer::draw_chunks_inner` for the current frame.
#[cfg_attr(not(any(feature = "uber-shaders", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActiveChunk {
    pub(crate) chunk_id: u64,
    pub(crate) offset: u32,
    pub(crate) len: u32,
    pub(crate) wide_len: u32,
    pub(crate) logical_start: u32,
}

/// Cumulative upload telemetry recorded by [`ChunkArena`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct ChunkArenaStats {
    pub chunk_hits: u64,
    pub chunk_misses: u64,
    pub chunk_bytes_uploaded: u64,
    pub spatial_bytes_uploaded: u64,
}

/// Rounds a chunk's instance count up to its bucketed slice capacity (`>= 16`, power-of-two up to
/// `1024`, then `+25%` rounded up to a `512`-instance multiple).
#[inline]
#[doc(hidden)]
pub const fn bucket_capacity(len: u32) -> u32 {
    if len == 0 {
        return 0;
    }
    if len <= MIN_CHUNK_CAP {
        return MIN_CHUNK_CAP;
    }
    if len <= POW2_BUCKET_MAX {
        return len.next_power_of_two();
    }
    let grown = len.saturating_add(len >> 2);
    match grown.checked_next_multiple_of(LARGE_BUCKET_ALIGN) {
        Some(v) => v,
        None => u32::MAX,
    }
}

/// Persistent GPU slice allocator and active draw list for [`crate::Renderer::prepare_chunks`].
#[doc(hidden)]
pub struct ChunkArena {
    pub(crate) buffer: Option<GrowBuffer>,
    pub(crate) slots: FxHashMap<u64, ChunkSlot>,
    pub(super) wide: RangePool,
    pub(super) compact: Option<Box<ChunkCompactArena>>,
    pub(super) global_chunk_epoch: u64,
    last_atlas_resets: u64,
    frame: u64,
    active: bool,
    pub(crate) active_chunks: Vec<ActiveChunk>,
    id_scratch: Vec<u64>,
    demand_scratch: Vec<layout::ChunkDemand>,
    pub(crate) held_paint: Option<(u64, usize)>,
    pub chunk_hits: u64,
    pub chunk_misses: u64,
    pub chunk_bytes_uploaded: u64,
    pub spatial_bytes_uploaded: u64,
}

impl Default for ChunkArena {
    fn default() -> Self {
        Self::new(0)
    }
}

impl ChunkArena {
    /// Creates an empty arena holding zero heap or GPU allocations.
    #[inline]
    pub fn new(atlas_resets: u64) -> Self {
        Self {
            buffer: None,
            slots: FxHashMap::default(),
            wide: RangePool::default(),
            compact: None,
            global_chunk_epoch: 1,
            last_atlas_resets: atlas_resets,
            frame: 0,
            active: false,
            active_chunks: Vec::new(),
            id_scratch: Vec::new(),
            demand_scratch: Vec::new(),
            held_paint: None,
            chunk_hits: 0,
            chunk_misses: 0,
            chunk_bytes_uploaded: 0,
            spatial_bytes_uploaded: 0,
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active && (self.buffer.is_some() || self.has_any_compact())
    }
    #[inline]
    pub(crate) fn has_any_compact(&self) -> bool {
        self.compact.as_deref().is_some_and(|c| !c.is_empty())
    }
    #[inline]
    pub(crate) fn compact_gpu_generation(&self) -> u64 {
        self.compact.as_deref().map_or(0, |c| c.gpu_generation)
    }
    #[inline]
    pub(crate) fn matches_ui_baseline(&self, paint: u64, len: usize) -> bool {
        self.held_paint == Some((paint, len))
    }
    #[inline]
    pub(crate) fn deactivate(&mut self) {
        self.active = false;
        self.active_chunks.clear();
        self.held_paint = None;
    }
    #[inline]
    pub fn epoch(&self) -> u64 {
        self.global_chunk_epoch
    }
    #[inline]
    pub fn frame(&self) -> u64 {
        self.frame
    }
    #[inline]
    pub fn total_cap(&self) -> u32 {
        self.wide.total_cap
    }
    #[inline]
    pub fn free_instances(&self) -> u32 {
        self.wide.free_len
    }
    #[inline]
    pub fn free_list(&self) -> &[(u32, u32)] {
        &self.wide.free
    }
    #[inline]
    pub fn slot(&self, chunk_id: u64) -> Option<&ChunkSlot> {
        self.slots.get(&chunk_id)
    }
    #[inline]
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn stats(&self) -> ChunkArenaStats {
        ChunkArenaStats {
            chunk_hits: self.chunk_hits,
            chunk_misses: self.chunk_misses,
            chunk_bytes_uploaded: self.chunk_bytes_uploaded,
            spatial_bytes_uploaded: self.spatial_bytes_uploaded,
        }
    }

    #[inline]
    pub fn reset_stats(&mut self) {
        self.chunk_hits = 0;
        self.chunk_misses = 0;
        self.chunk_bytes_uploaded = 0;
        self.spatial_bytes_uploaded = 0;
    }

    #[inline]
    pub fn advance_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1).max(1);
    }

    /// Bumps the global chunk epoch so every cached slot re-uploads on next use without dropping
    /// the currently drawn buffer before the next `prepare_chunks`.
    #[inline]
    pub fn invalidate(&mut self) {
        self.global_chunk_epoch = self.global_chunk_epoch.wrapping_add(1).max(1);
        self.held_paint = None;
    }

    /// Invalidates all cached slots whenever `atlas.resets()` changed.
    #[inline]
    pub fn sync_atlas_resets(&mut self, atlas_resets: u64) -> bool {
        if self.last_atlas_resets != atlas_resets {
            self.last_atlas_resets = atlas_resets;
            self.invalidate();
            true
        } else {
            false
        }
    }

    /// Clears all logical slot assignments and bumps the epoch ahead of a full repack or buffer
    /// recreation.
    pub fn reset_slots(&mut self) {
        self.slots.clear();
        self.wide.clear();
        self.compact = None;
        self.invalidate();
    }

    #[inline]
    pub(super) fn hit_slot(&self, chunk: &DrawChunkRef<'_>) -> Option<&ChunkSlot> {
        self.slots.get(&chunk.chunk_id).filter(|s| {
            s.epoch == self.global_chunk_epoch
                && s.revision == chunk.revision
                && s.len as usize == chunk.instances.len()
        })
    }

    #[inline]
    pub fn is_hit(&self, chunk: &DrawChunkRef<'_>) -> bool {
        self.hit_slot(chunk).is_some()
    }

    #[inline]
    pub(crate) fn has_nonempty_slot(&self, chunk_id: u64) -> bool {
        self.slots
            .get(&chunk_id)
            .is_some_and(|s| s.cap > 0 || s.compact.is_some())
    }

    /// Allocates a best-fit slice of `cap` instances from the free list or bumps `total_cap`.
    #[inline]
    pub fn alloc_range(&mut self, cap: u32) -> Option<u32> {
        self.wide.alloc(cap)
    }

    /// Returns `[offset .. offset + cap)` to the sorted coalescing free list, trimming `total_cap`
    /// when the coalesced span reaches the end of the arena.
    #[inline]
    pub fn free_range(&mut self, offset: u32, cap: u32) {
        self.wide.free(offset, cap);
    }

    /// Inserts or updates a logical slot for `chunk_id`, returning `Some((offset, needs_upload))`.
    pub fn place_chunk(&mut self, chunk_id: u64, len: u32, revision: u64) -> Option<(u32, bool)> {
        if len == 0 {
            if let Some(old) = self.slots.remove(&chunk_id) {
                self.wide.free(old.offset, old.cap);
                Self::release_slot_compact(&mut self.compact, old.compact);
            }
            return Some((0, false));
        }
        let (frame, epoch) = (self.frame, self.global_chunk_epoch);
        {
            let Self { slots, compact, .. } = self;
            if let Some(slot) = slots.get_mut(&chunk_id) {
                if slot.epoch == epoch && slot.revision == revision && slot.len == len {
                    slot.last_used_frame = frame;
                    return Some((slot.offset, false));
                }
                if len <= slot.cap {
                    (slot.len, slot.revision, slot.last_used_frame, slot.epoch) =
                        (len, revision, frame, epoch);
                    slot.bounds = LocalBounds::Unbounded;
                    slot.block_bounds.clear();
                    if (len as usize) <= CHUNK_BOUNDS_BLOCK && slot.block_bounds.capacity() > 0 {
                        slot.block_bounds.shrink_to_fit();
                    }
                    slot.compact_flags = 0;
                    Self::release_slot_compact(compact, slot.compact.take());
                    return Some((slot.offset, true));
                }
            }
        }
        if let Some(old) = self.slots.remove(&chunk_id) {
            self.wide.free(old.offset, old.cap);
            Self::release_slot_compact(&mut self.compact, old.compact);
        }
        let cap = bucket_capacity(len);
        let offset = self.wide.alloc(cap)?;
        self.slots
            .insert(chunk_id, ChunkSlot::empty(offset, len, cap, revision, frame, epoch));
        Some((offset, true))
    }

    /// Evicts chunks unused past [`STALE_EVICT_FRAMES`] (or [`BUDGET_EVICT_FRAMES`] above
    /// [`EVICT_BUDGET_CAP`]). Never evicts slots used on the current frame.
    pub fn evict_stale(&mut self) -> usize {
        let stale_age = if self.wide.total_cap > EVICT_BUDGET_CAP {
            BUDGET_EVICT_FRAMES
        } else {
            STALE_EVICT_FRAMES
        };
        let frame = self.frame;
        let mut count = 0usize;
        let Self {
            slots,
            wide,
            compact,
            ..
        } = self;
        slots.retain(|_, s| {
            let stale =
                s.last_used_frame < frame && s.last_used_frame.saturating_add(stale_age) < frame;
            if stale {
                wide.free(s.offset, s.cap);
                Self::release_slot_compact(compact, s.compact.take());
                count += 1;
            }
            !stale
        });
        count
    }

    /// Drops slots not referenced on the latest active frame during visible idle rest, dropping
    /// the wide GPU buffer when no surviving slot needs wide capacity (`OwnedBuffer` defers
    /// WebGPU destruction past open tracked encoders).
    pub(crate) fn evict_unused_for_idle(&mut self) {
        let frame = self.frame;
        let Self {
            slots,
            wide,
            compact,
            ..
        } = self;
        slots.retain(|_, s| {
            let keep = s.last_used_frame == frame;
            if !keep {
                wide.free(s.offset, s.cap);
                Self::release_slot_compact(compact, s.compact.take());
            }
            keep
        });
        if let Some(ca) = compact.as_deref_mut() {
            ca.pending.release_for_idle();
            if ca.is_empty() {
                *compact = None;
            }
        }
        if self.slots.values().all(|s| s.cap == 0) {
            self.buffer = None;
            self.wide.clear();
            self.wide.free.shrink_to_fit();
            if self.slots.is_empty() {
                self.deactivate();
                self.slots.shrink_to_fit();
            }
        }
        self.active_chunks.shrink_to_fit();
        self.id_scratch.clear();
        self.id_scratch.shrink_to_fit();
        self.demand_scratch.clear();
        self.demand_scratch.shrink_to_fit();
    }

    /// Returns `true` when fragmentation exceeds 50% above `1 MiB` and no drawn encoder is
    /// outstanding.
    #[inline]
    pub fn should_compact(&self, outstanding_encoders: usize) -> bool {
        self.wide.should_compact(outstanding_encoders, COMPACT_MIN_CAP)
    }

    /// Resets logical slots and bumps the epoch when [`Self::should_compact`] holds.
    #[inline]
    pub fn compact_if_needed(&mut self, outstanding_encoders: usize) -> bool {
        if self.should_compact(outstanding_encoders) {
            self.reset_slots();
            true
        } else {
            false
        }
    }

    /// Rust-heap bytes held inside this arena's map and vectors (`0` when empty).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        let map = self
            .slots
            .capacity()
            .saturating_mul(size_of::<(u64, ChunkSlot)>());
        let nested: usize = self
            .slots
            .values()
            .map(|s| {
                s.kinds.capacity().saturating_mul(size_of::<RunKind>())
                    + s.batches
                        .capacity()
                        .saturating_mul(size_of::<(Range<u32>, BatchBind)>())
                    + s.block_bounds
                        .capacity()
                        .saturating_mul(size_of::<LocalBounds>())
                    + s.compact
                        .as_deref()
                        .map_or(0, |c| size_of::<ChunkCompactSlot>() + c.heap_bytes())
            })
            .sum();
        let compact = self
            .compact
            .as_deref()
            .map_or(0, |c| size_of::<ChunkCompactArena>() + c.heap_bytes());
        map + nested
            + compact
            + self.wide.heap_bytes()
            + self
                .active_chunks
                .capacity()
                .saturating_mul(size_of::<ActiveChunk>())
            + self.id_scratch.capacity().saturating_mul(size_of::<u64>())
            + self.demand_scratch.capacity().saturating_mul(size_of::<layout::ChunkDemand>())
    }

    #[inline]
    pub(crate) fn buffer_residency(&self) -> Option<(u64, u64)> {
        let buf = self.buffer.as_ref()?;
        let alloc = buf.buffer().size();
        let live: u32 = self
            .active_chunks
            .iter()
            .map(|c| c.wide_len)
            .fold(0u32, u32::saturating_add);
        let used = u64::from(live)
            .saturating_mul(size_of::<Instance>() as u64)
            .min(alloc);
        Some((alloc, used))
    }
}
