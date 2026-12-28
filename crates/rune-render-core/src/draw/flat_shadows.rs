#![forbid(unsafe_code)]
//! Flat-core (`not(feature = "uber-shaders")`) `Kind::Shadow` lowering and wide-run drawing.
//!
//! When `uber-shaders` is disabled, `Renderer` boots on `Uber::FlatCore` (`rect_fast.wgsl` plus
//! `glyph_compact_unfaded.wgsl` from `FLAT_CORE_ARCHIVE`). Because `rect_fast.wgsl` ignores
//! `params.y` (`Kind`) and renders every instance as a rounded rectangle with optional feather
//! `params.z`, `Kind::Shadow` instances are lowered into a dedicated vertex buffer of outset,
//! feathered `Kind::Rect` instances and non-rect wide markers/primitives are skipped during draw.
//!
//! `Renderer::try_create_warm` (and `try_set_format`) reject adapters/formats where
//! `glyph_compact_unfaded` is unsupported or fails to build, so `CompactGlyphState::Unsupported`
//! cannot silently drop text or shadows on boot. Call `forget_slot` on any upload invalidation or
//! encoder rotation so shadow-only (`Inactive`) frames always re-upload cleanly.

use std::fmt;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_staging::{GrowBuffer, Staging};

use super::{GlyphPackStats, RunKind, set_pipeline_preserving_style_block};
use crate::{Instance, Kind, pack_kind_spatial, pass};

/// Lowers one `Kind::Shadow` instance into an outset, feathered `Kind::Rect` compatible with
/// `rect_fast.wgsl`.
#[inline]
pub(crate) fn lower_shadow_to_rect(inst: &Instance) -> Instance {
    let sigma = if inst.params[2].is_finite() { inst.params[2].max(0.0) } else { 0.0 };
    let outset = sigma * 0.5;
    let feather = (sigma * 2.0).max(0.5);
    let mut radii = if inst.uv[2] > 0.0 {
        let r = if inst.radii[0].is_finite() { inst.radii[0].abs() } else { 0.0 };
        [r; 4]
    } else {
        inst.radii.map(|r| if r.is_finite() { r.abs() } else { 0.0 })
    };
    for r in &mut radii {
        *r += outset;
    }
    // Preserve relative band windows (`uv.z < 0`) across the outset shift so banded shadows stay
    // seam-free; drop native-material interior-hole coordinates (`uv.z > 0`).
    let uv = if inst.uv[2] < 0.0 {
        [
            inst.uv[0] + outset,
            inst.uv[1] + outset,
            inst.uv[2] - outset,
            inst.uv[3] + outset,
        ]
    } else {
        [0.0; 4]
    };
    Instance {
        rect: [
            inst.rect[0] - outset,
            inst.rect[1] - outset,
            inst.rect[2] + outset * 2.0,
            inst.rect[3] + outset * 2.0,
        ],
        radii,
        fill: inst.fill,
        border: [0.0; 4],
        params: [0.0, pack_kind_spatial(Kind::Rect, inst.spatial_id()), feather, 1.0],
        uv,
        clip: inst.clip,
        fade: [0; 4],
    }
}

/// Minimum slot floor when shrinking `FlatShadows` CPU/GPU buffers (`16 * 128 B = 2 KiB`),
/// matching the initial allocation in [`sync_slot`].
pub(super) const MIN_SLOTS: usize = 16;
pub(super) const MIN_BUFFER_BYTES: u64 = (MIN_SLOTS * std::mem::size_of::<Instance>()) as u64;

/// Lazily allocated GPU vertex buffer holding lowered `Kind::Shadow` instances for one frame.
pub(crate) struct FlatShadows {
    pub(super) slots: Vec<u32>,
    pub(super) lowered: Vec<Instance>,
    pub(super) prev: Vec<u8>,
    pub(super) buffer: Option<GrowBuffer>,
    pub(super) dirty: bool,
    force_recreate: bool,
}

impl fmt::Debug for FlatShadows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FlatShadows")
            .field("count", &self.slots.len())
            .field("dirty", &self.dirty)
            .finish()
    }
}

impl FlatShadows {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            lowered: Vec::new(),
            prev: Vec::new(),
            buffer: None,
            dirty: false,
            force_recreate: false,
        }
    }

    pub(crate) fn mark_dirty(&mut self, force_recreate: bool) {
        self.prev.clear();
        self.dirty = true;
        self.force_recreate |= force_recreate;
    }

    /// Shrinks an oversized GPU shadow buffer (`4x` immediate / `2x` cooldown via
    /// [`GrowBuffer::shrink_if_oversized`] down to [`MIN_BUFFER_BYTES`]) and trims oversized CPU
    /// scratch vectors (`2x` hysteresis down to their `16`-shadow floor). Returns `true` only when
    /// the GPU buffer was replaced, marking `self` dirty so the next [`sync_slot`] re-uploads.
    pub(crate) fn shrink_if_oversized(&mut self, device: &rune_gpu::Device) -> bool {
        let used_bytes = (self.lowered.len() as u64).saturating_mul(std::mem::size_of::<Instance>() as u64);
        let gpu_replaced = self
            .buffer
            .as_mut()
            .is_some_and(|buf| buf.shrink_if_oversized(device, used_bytes, MIN_BUFFER_BYTES));
        if gpu_replaced {
            self.prev.clear();
            self.dirty = true;
        }
        let prev_floor = self.lowered.len().max(MIN_SLOTS).saturating_mul(std::mem::size_of::<Instance>());
        shrink_vec_2x(&mut self.slots, MIN_SLOTS);
        shrink_vec_2x(&mut self.lowered, MIN_SLOTS);
        shrink_vec_2x(&mut self.prev, prev_floor);
        gpu_replaced
    }

    /// Logical GPU bytes currently allocated for lowered shadows, or `None` before the first
    /// shadow frame allocates the vertex buffer.
    #[inline]
    pub(crate) fn allocated_gpu_bytes(&self) -> Option<u64> {
        self.buffer.as_ref().map(|buf| buf.buffer().size())
    }
}

#[inline]
pub(super) fn shrink_vec_2x<T>(vec: &mut Vec<T>, min_cap: usize) {
    let target = vec.len().max(min_cap);
    if vec.capacity() > target.saturating_mul(2) {
        vec.shrink_to(target);
    }
}

/// Invalidates any cached shadow upload (including shadow-only `Inactive` frames) so the next
/// frame re-uploads, forcing GPU buffer reallocation when `force_recreate` is set.
#[inline]
pub(crate) fn forget_slot(slot: &mut Option<FlatShadows>, force_recreate: bool) {
    if let Some(fs) = slot.as_mut() {
        fs.mark_dirty(force_recreate);
    }
}

/// Rebuilds and uploads lowered `Kind::Shadow` instances into `slot` whenever they change.
pub(crate) fn sync_slot(
    slot: &mut Option<FlatShadows>,
    device: &rune_gpu::Device,
    staging: &Staging,
    instances: &[Instance],
) {
    let has_any = instances.iter().any(|i| i.kind() == Some(Kind::Shadow));
    if !has_any {
        if let Some(fs) = slot.as_mut() {
            fs.slots.clear();
            fs.lowered.clear();
            fs.prev.clear();
            fs.dirty = false;
        }
        return;
    }
    let fs = slot.get_or_insert_with(FlatShadows::new);
    fs.slots.clear();
    fs.lowered.clear();
    for (idx, inst) in instances.iter().enumerate() {
        if inst.kind() == Some(Kind::Shadow)
            && let Ok(slot_idx) = u32::try_from(idx)
        {
            fs.slots.push(slot_idx);
            fs.lowered.push(lower_shadow_to_rect(inst));
        }
    }
    let force = std::mem::take(&mut fs.force_recreate);
    let buf = fs.buffer.get_or_insert_with(|| {
        GrowBuffer::new(
            device,
            "flat shadows",
            rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            std::mem::size_of::<Instance>(),
            fs.lowered.len().max(MIN_SLOTS),
            0,
        )
    });
    let recreated = buf.ensure_or_recreate(device, fs.lowered.len(), force);
    let bytes: &[u8] = bytemuck::cast_slice(&fs.lowered);
    if fs.dirty || recreated || fs.prev.as_slice() != bytes {
        staging.write_buffer(buf.buffer(), 0, bytes);
        fs.prev.clear();
        fs.prev.extend_from_slice(bytes);
        fs.dirty = false;
    }
}

#[inline]
const fn is_rect_run(kind: RunKind) -> bool {
    matches!(
        kind,
        RunKind::Rect
            | RunKind::RectLarge
            | RunKind::RectFast
            | RunKind::RectFastLarge
            | RunKind::RectOpaqueFlat
            | RunKind::RectOpaqueFlatLarge
    )
}

static WARNED_UNSUPPORTED: AtomicBool = AtomicBool::new(false);

#[cold]
#[inline(never)]
fn warn_unsupported_kind(kind: RunKind) {
    if WARNED_UNSUPPORTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let msg = format!(
        "Uber::FlatCore skipped unsupported primitive {kind:?} because `uber-shaders` is disabled; enable `uber-shaders` on `rune` to render non-flat primitives"
    );
    #[cfg(not(target_arch = "wasm32"))]
    rune_core::eprintln_lossy!("rune: {msg} (further warnings suppressed)");
    #[cfg(target_arch = "wasm32")]
    web_sys::console::warn_1(&format!("rune: {msg} (further warnings suppressed)").into());
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Shader,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::ShaderPipelineFallback,
        None,
        &msg,
    );
}

/// Draws `run` under `Uber::FlatCore`, emitting `Kind::Rect` runs from `instances`, lowered
/// `Kind::Shadow` runs from `flat_shadows`, and skipping non-rect markers/primitives so
/// `rect_fast.wgsl` never paints solid boxes over layer markers or uncompacted glyphs (emitting
/// a one-shot warning and `ShaderPipelineFallback` diagnostic the first time a primitive is
/// skipped).
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_wide_flat_run(
    raw_pass: &mut rune_gpu::RenderPass<'_>,
    state: &mut pass::PassRenderState,
    pipeline: &rune_gpu::RenderPipeline,
    renderer_id: u64,
    wide_buf_addr: usize,
    instances: &GrowBuffer,
    kinds: &[RunKind],
    flat_shadows: Option<&FlatShadows>,
    run: Range<u32>,
    mut local_glyph_pack: Option<&mut GlyphPackStats>,
    local_draws: &mut u32,
) {
    let pipe_addr = std::ptr::from_ref(pipeline).addr();
    let mut i = run.start;
    while i < run.end {
        let Some(&kind) = kinds.get(i as usize) else {
            break;
        };
        if is_rect_run(kind) {
            let seg_start = i;
            i += 1;
            while i < run.end && kinds.get(i as usize).copied().is_some_and(is_rect_run) {
                i += 1;
            }
            if set_pipeline_preserving_style_block(state, renderer_id, pipe_addr) {
                raw_pass.set_pipeline(pipeline);
                if let Some(stats) = local_glyph_pack.as_deref_mut() {
                    stats.pipeline_binds += 1;
                }
            }
            if state.set_vertex(renderer_id, wide_buf_addr) {
                raw_pass.set_vertex_buffer(0, instances.slice(..));
                if let Some(stats) = local_glyph_pack.as_deref_mut() {
                    stats.vertex_buffer_binds += 1;
                }
            }
            *local_draws = local_draws.saturating_add(1);
            raw_pass.draw(0..crate::draw::FAST_SHAPE_VERTICES, seg_start..i);
        } else if kind == RunKind::Shadow
            && let Some(fs) = flat_shadows
            && let Some(buf) = fs.buffer.as_ref()
            && let Ok(first_idx) = fs.slots.binary_search(&i)
        {
            let mut count = 1u32;
            while i + count < run.end
                && kinds.get((i + count) as usize) == Some(&RunKind::Shadow)
                && fs.slots.get(first_idx + count as usize) == Some(&(i + count))
            {
                count += 1;
            }
            if set_pipeline_preserving_style_block(state, renderer_id, pipe_addr) {
                raw_pass.set_pipeline(pipeline);
                if let Some(stats) = local_glyph_pack.as_deref_mut() {
                    stats.pipeline_binds += 1;
                }
            }
            let shadow_addr = std::ptr::from_ref(buf.buffer()).addr();
            if state.set_vertex(renderer_id, shadow_addr) {
                raw_pass.set_vertex_buffer(0, buf.slice(..));
                if let Some(stats) = local_glyph_pack.as_deref_mut() {
                    stats.vertex_buffer_binds += 1;
                }
            }
            *local_draws = local_draws.saturating_add(1);
            let s = first_idx as u32;
            raw_pass.draw(0..crate::draw::FAST_SHAPE_VERTICES, s..s + count);
            i += count;
        } else {
            if !WARNED_UNSUPPORTED.load(Ordering::Relaxed) {
                warn_unsupported_kind(kind);
            }
            i += 1;
        }
    }
}
