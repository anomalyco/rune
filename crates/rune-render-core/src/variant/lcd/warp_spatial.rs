//! Windows DX12 WARP spatial-node pipeline avoidance and compiler-free CPU flattening.
//!
//! On Windows D3D12 WARP (`Microsoft Basic Render Driver`, `Dx12` + `Cpu`), monolithic Windfoil
//! uber shaders (`uber.fs` and `uber.fs-dual`, whether loaded from precompiled DXBC or compiled at
//! runtime from WGSL) can silently drop or corrupt spatially tagged (`spatial_id != 0`) instances.
//! Non-Windows targets, hardware GPUs, non-WARP software backends, and Classic/FlatCore renderers
//! are unaffected.
//!
//! When a Windows DX12 WARP Windfoil frame carries active spatial nodes or any nonzero instance
//! `spatial_id` (including identity-only spatial tables where `flat_fallback_spatial_nodes` passed
//! `&[]`), this module:
//! 1. Ensures pinned per-kind pipelines are started and ready without Frame-1 deferral.
//! 2. Checks every required `RunKind`'s specific pinned slot (respecting `RUNE_PINNED=off` and
//!    spatial fast-path blocks) rather than accepting any single ready slot.
//! 3. Lazily compiles outline-free Classic `shader.wgsl` against the renderer's layout when a
//!    general fallback is needed and a runtime WGSL compiler is registered (never caching `None`
//!    merely because no compiler was registered yet, so later registration works).
//! 4. Falls back to CPU-flattening nonzero `spatial_id` instances to `spatial_id = 0` (exact
//!    offset translation, opacity scaling, and up-to-4-hop clip/fade composition) whenever Classic
//!    is unavailable (no WGSL compiler / lean build), an outline glyph lacks `PINNED_SLOT_GLYPH`,
//!    or the frame uses extra formats or additive `Blend::PlusLighter` layers where pinned
//!    splitting is disabled.

#![forbid(unsafe_code)]

use crate::draw::{RunKind, RunPipeline};
use crate::variant::{
    PINNED_SLOT_GLYPH, PINNED_SLOT_IMAGE_FAST, PINNED_SLOT_RECT_FAST, PINNED_SLOT_RECT_OPAQUE,
    PINNED_SLOTS,
};
use crate::{Instance, Kind, MAX_SPATIAL_NODES, SPATIAL_PARAMS_MASK, SPATIAL_PARAMS_TAG, SpatialNode};

const SPATIAL_ID_PAYLOAD_MASK: u32 = 0x000F_FFF0;

/// Returns `true` when `inst.params[1]` carries a raw nonzero tagged `spatial_id` matching
/// `shader.wgsl`'s `has_sp` predicate (including unknown low-nibble kinds).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[inline]
pub(crate) fn instance_has_spatial_id(inst: &Instance) -> bool {
    let bits = inst.params[1].to_bits();
    (bits & SPATIAL_PARAMS_MASK) == SPATIAL_PARAMS_TAG && (bits & SPATIAL_ID_PAYLOAD_MASK) != 0
}

/// Returns `true` when `kind` cannot be rendered solely by a specialized pinned or LCD-atlas
/// pipeline under `(ready, has_lcd_atlas, is_lcd_frame)` without hitting the general base pipeline.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[inline]
pub(crate) const fn kind_needs_general_fallback(
    kind: RunKind,
    ready: [bool; PINNED_SLOTS],
    has_lcd_atlas: bool,
    is_lcd_frame: bool,
) -> bool {
    match kind.pipeline(ready, is_lcd_frame) {
        RunPipeline::General => true,
        RunPipeline::Lcd => match kind {
            RunKind::LcdGlyph => !has_lcd_atlas && !ready[PINNED_SLOT_GLYPH],
            RunKind::LcdOutlineGlyph => !ready[PINNED_SLOT_GLYPH],
            _ => true,
        },
        _ => false,
    }
}

/// Builds the conservative draw-time pinned readiness mask used at `prepare` time to decide
/// whether a WARP spatial frame needs Classic or CPU-flatten fallback.
///
/// Clears all slots when `pinned_off` (`RUNE_PINNED=off`), always clears `PINNED_SLOT_RECT_OPAQUE`
/// because `opaque_safe` depends on draw-time viewport/origin, and clears `RectFast`/`ImageFast`
/// when spatial fast-path blocks are active.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[inline]
pub(crate) const fn conservative_ready_mask(
    mut ready: [bool; PINNED_SLOTS],
    pinned_off: bool,
    sp_blocks: (bool, bool, bool),
) -> [bool; PINNED_SLOTS] {
    if pinned_off {
        return [false; PINNED_SLOTS];
    }
    ready[PINNED_SLOT_RECT_OPAQUE] = false;
    if sp_blocks.1 {
        ready[PINNED_SLOT_RECT_FAST] = false;
    }
    if sp_blocks.2 {
        ready[PINNED_SLOT_IMAGE_FAST] = false;
    }
    ready
}

/// Flattens a single instance's `spatial_id` chain (up to 4 `fade_parent` hops) directly into
/// `inst` and clears its `spatial_id` tag to `0`, matching `shader.wgsl`'s `base_vs` and
/// `eval_spatial` (including raw-tagged unknown kinds and out-of-range/missing slots mapping to
/// [`SpatialNode::IDENTITY`]).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn flatten_instance_spatial(inst: &mut Instance, nodes: &[SpatialNode]) {
    if !instance_has_spatial_id(inst) {
        return;
    }
    let bits = inst.params[1].to_bits();
    let raw_sid = ((bits >> 4) & 0xFFFF) as usize;
    if inst.kind().is_some() {
        *inst = inst.with_spatial_id(0);
    } else {
        inst.params[1] = (bits & 0xF) as f32;
    }
    if matches!(inst.kind(), Some(Kind::LayerEnd)) || raw_sid == 0 || raw_sid >= MAX_SPATIAL_NODES {
        return;
    }
    let Some(&sn0) = nodes.get(raw_sid) else {
        return;
    };
    let [dx, dy] = sn0.offset;
    if sn0.opacity.is_nan() || sn0.opacity <= 0.0 || !dx.is_finite() || !dy.is_finite() {
        inst.clip = [0.0; 4];
        inst.fade = [0; 4];
        return;
    }
    if sn0.opacity < 1.0 {
        inst.scale_opacity(sn0.opacity);
    }
    if dx != 0.0 || dy != 0.0 {
        inst.translate(dx, dy);
    }
    let mut cur = raw_sid;
    for _ in 0..4 {
        let sn = nodes.get(cur).copied().unwrap_or(SpatialNode::IDENTITY);
        let (next_clip, next_fade) =
            crate::upload::flat_layers::compose_clip_fade(sn.clip, sn.fade, inst.clip, inst.fade);
        inst.clip = next_clip;
        inst.fade = next_fade;
        if !(inst.clip[2] > inst.clip[0] && inst.clip[3] > inst.clip[1]) {
            break;
        }
        let parent = ((sn.meta >> 8) & 0xFF) as usize;
        if parent == 0 {
            break;
        }
        cur = parent;
    }
}

/// Per-renderer Windows DX12 WARP spatial-avoidance state (stored inside `PinnedState`).
#[cfg(target_os = "windows")]
#[derive(Default)]
pub(crate) struct WarpSpatialState {
    pub(crate) is_dx12_warp: bool,
    /// Cached outline-free Classic pipeline for `format`. Only written once compilation was
    /// actually attempted with a registered WGSL compiler (never caches `NoWgslCompiler`).
    classic_general: Option<(rune_gpu::TextureFormat, Option<rune_gpu::RenderPipeline>)>,
    /// Whether the prepared frame's unflattened input contained any instance with `spatial_id != 0`
    /// (catches identity-only spatial tables where `flat_fallback_spatial_nodes` returned `&[]`).
    pub(crate) has_nonzero_spatial_ids: bool,
    /// Whether the currently uploaded flat instance buffer was CPU-flattened to `spatial_id = 0`
    /// so draw passes do not need to replace `&self.pipeline` or force-split.
    pub(crate) flattened_current_frame: bool,
    /// Reusable scratch buffer for CPU-flattened flat-path frames.
    flat_scratch: Vec<Instance>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) force_no_wgsl_compiler: bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub(crate) flatten_count: u64,
}

#[cfg(target_os = "windows")]
impl WarpSpatialState {
    #[inline]
    pub(crate) fn for_warp(is_dx12_warp: bool) -> Self {
        Self { is_dx12_warp, ..Self::default() }
    }

    #[inline]
    pub(crate) fn classic_for(
        &self,
        format: rune_gpu::TextureFormat,
    ) -> Option<&rune_gpu::RenderPipeline> {
        self.classic_general.as_ref().filter(|(f, _)| *f == format).and_then(|(_, p)| p.as_ref())
    }

    #[inline]
    pub(crate) fn return_flat_scratch(&mut self, mut buf: Vec<Instance>) {
        buf.clear();
        self.flat_scratch = buf;
    }
}

#[cfg(target_os = "windows")]
impl crate::Renderer {
    #[inline]
    fn warp_pinned_off() -> bool {
        #[cfg(feature = "frame-profile")]
        {
            crate::pinned_forced() == Some(false)
        }
        #[cfg(not(feature = "frame-profile"))]
        {
            false
        }
    }

    fn ensure_warp_pinned_ready(&mut self, device: &rune_gpu::Device) {
        if self.pinned.is_none() && !self.pinned_building.is_building() {
            self.start_pinned(device);
        }
        if self.pinned_building.is_building() {
            self.wait_pinned();
        }
    }

    fn warp_ready_and_atlas(&self) -> ([bool; PINNED_SLOTS], bool) {
        let pinned_off = Self::warp_pinned_off();
        let raw = self.pinned.as_deref().map_or([false; PINNED_SLOTS], crate::draw::pinned_mask);
        let ready = conservative_ready_mask(raw, pinned_off, self.uploads.spatial_fast_path_blocks());
        let has_lcd_atlas = !pinned_off && self.lcd.atlas().is_some();
        (ready, has_lcd_atlas)
    }

    fn ensure_warp_classic_general(&mut self, device: &rune_gpu::Device) -> bool {
        if let Some((fmt, cached)) = &self.pinned_building.warp.classic_general
            && *fmt == self.format
        {
            return cached.is_some();
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if self.pinned_building.warp.force_no_wgsl_compiler {
            return false;
        }
        if rune_gpu::dx12::shader::wgsl_compiler().is_none() {
            return false;
        }
        let classic = crate::uber_wgsl::classic();
        if classic.is_empty() || classic.starts_with("b3:") {
            return false;
        }
        let built = super::super::compile(device, classic, |shader| {
            crate::Renderer::pipeline(
                device,
                &self.layout,
                shader,
                self.format,
                self.vertex_entry,
                crate::Blend::SourceOver,
            )
        })
        .ok()
        .map(|(_, p)| p);
        let ok = built.is_some();
        self.pinned_building.warp.classic_general = Some((self.format, built));
        ok
    }

    fn instances_warp_requirements(&self, instances: &[Instance]) -> (bool, bool) {
        let (ready, has_lcd_atlas) = self.warp_ready_and_atlas();
        let is_lcd = self.lcd_frame;
        let has_glyph_pinned = ready[PINNED_SLOT_GLYPH];
        let mut needs_general = false;
        let mut has_outline_without_k2 = false;
        let mut has_additive = false;
        let mut has_layers = false;
        for inst in instances {
            if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) {
                has_layers = true;
                if inst.layer_blend() == crate::Blend::PlusLighter {
                    has_additive = true;
                }
            }
            if !instance_has_spatial_id(inst) {
                continue;
            }
            let kind = RunKind::of(inst);
            if !has_glyph_pinned && matches!(kind, RunKind::OutlineGlyph | RunKind::LcdOutlineGlyph) {
                has_outline_without_k2 = true;
            }
            if !needs_general && kind_needs_general_fallback(kind, ready, has_lcd_atlas, is_lcd) {
                needs_general = true;
            }
        }
        let force_flatten = has_outline_without_k2
            || has_additive
            || !self.extra.is_empty()
            || (has_layers && self.layer_format() != self.format);
        (force_flatten, needs_general || force_flatten)
    }

    /// Prepares Windows DX12 WARP spatial-node protection for a flat `prepare_inner_impl` frame.
    /// Returns `Some(flattened)` when instances must be uploaded with `spatial_id = 0`.
    pub(crate) fn prepare_warp_spatial_flat(
        &mut self,
        device: &rune_gpu::Device,
        instances: &[Instance],
    ) -> Option<Vec<Instance>> {
        self.pinned_building.warp.flattened_current_frame = false;
        if !self.avoid_warp_uber_for_spatial() {
            self.pinned_building.warp.has_nonzero_spatial_ids = false;
            return None;
        }
        let has_nz = instances.iter().any(instance_has_spatial_id);
        self.pinned_building.warp.has_nonzero_spatial_ids = has_nz;
        if !has_nz && !self.uploads.has_active_spatial_nodes() {
            return None;
        }
        self.ensure_warp_pinned_ready(device);
        let (force_flatten, needs_general) = self.instances_warp_requirements(instances);
        if !needs_general {
            return None;
        }
        if !force_flatten && self.ensure_warp_classic_general(device) {
            return None;
        }
        if !has_nz {
            return None;
        }
        let mut scratch = std::mem::take(&mut self.pinned_building.warp.flat_scratch);
        scratch.clear();
        scratch.extend_from_slice(instances);
        let nodes = self.uploads.active_spatial_nodes();
        for inst in &mut scratch {
            flatten_instance_spatial(inst, nodes);
        }
        self.pinned_building.warp.has_nonzero_spatial_ids = false;
        self.pinned_building.warp.flattened_current_frame = true;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.pinned_building.warp.flatten_count =
                self.pinned_building.warp.flatten_count.saturating_add(1);
        }
        self.uploads.next = None;
        self.uploads.next_prefix = None;
        Some(scratch)
    }

    /// Prepares Windows DX12 WARP spatial-node protection for a `prepare_chunks` frame.
    /// Returns `true` when the caller should fall back to `prepare_chunks_fallback` (flat
    /// CPU-flattening to `spatial_id = 0`).
    #[cfg(any(feature = "uber-shaders", test))]
    pub(crate) fn prepare_warp_spatial_chunks_needs_flatten(
        &mut self,
        device: &rune_gpu::Device,
        chunks: &[crate::DrawChunkRef<'_>],
    ) -> bool {
        self.pinned_building.warp.flattened_current_frame = false;
        if !self.avoid_warp_uber_for_spatial() {
            self.pinned_building.warp.has_nonzero_spatial_ids = false;
            return false;
        }
        let has_nz = chunks
            .iter()
            .any(|c| c.spatial_id != 0 || c.instances.iter().any(instance_has_spatial_id));
        self.pinned_building.warp.has_nonzero_spatial_ids = has_nz;
        if !has_nz && !self.uploads.has_active_spatial_nodes() {
            return false;
        }
        self.ensure_warp_pinned_ready(device);
        let (ready, has_lcd_atlas) = self.warp_ready_and_atlas();
        let is_lcd = self.lcd_frame;
        let has_glyph_pinned = ready[PINNED_SLOT_GLYPH];
        let mut needs_general = false;
        let mut has_outline_without_k2 = false;
        for c in chunks {
            for inst in c.instances {
                if !instance_has_spatial_id(inst) {
                    continue;
                }
                let kind = RunKind::of(inst);
                if !has_glyph_pinned
                    && matches!(kind, RunKind::OutlineGlyph | RunKind::LcdOutlineGlyph)
                {
                    has_outline_without_k2 = true;
                }
                if !needs_general
                    && kind_needs_general_fallback(kind, ready, has_lcd_atlas, is_lcd)
                {
                    needs_general = true;
                }
            }
        }
        let force_flatten = has_outline_without_k2 || !self.extra.is_empty();
        if !force_flatten && !needs_general {
            return false;
        }
        if !force_flatten && self.ensure_warp_classic_general(device) {
            return false;
        }
        has_nz
    }

    /// Test-only: treat the runtime WGSL compiler as absent on this renderer so compiler-free
    /// CPU-flatten fallback and non-sticky `NoWgslCompiler` handling can be verified.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn set_warp_force_no_wgsl_compiler(&mut self, force: bool) {
        self.pinned_building.warp.force_no_wgsl_compiler = force;
    }

    /// Test-only: count of frames CPU-flattened to `spatial_id = 0` on Windows DX12 WARP.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn warp_spatial_flatten_count(&self) -> u64 {
        self.pinned_building.warp.flatten_count
    }

    /// Test-only: whether an outline-free Classic general fallback pipeline is cached for `format`.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn has_warp_classic_general(&self) -> bool {
        self.pinned_building.warp.classic_for(self.format).is_some()
    }
}

#[cfg(test)]
mod tests {
    use bytemuck::Zeroable as _;

    use super::*;
    use crate::{KIND_RECT, NO_CLIP, SPATIAL_PARAMS_TAG};

    #[test]
    fn conservative_ready_and_per_kind_coverage_check_each_slot() {
        let mut all = [true; PINNED_SLOTS];
        let ready = conservative_ready_mask(all, false, (false, false, false));
        assert!(!ready[PINNED_SLOT_RECT_OPAQUE]);
        assert!(!kind_needs_general_fallback(RunKind::RectOpaqueFlat, ready, false, false));
        assert!(!kind_needs_general_fallback(RunKind::Rect, ready, false, false));
        assert!(!kind_needs_general_fallback(RunKind::LcdGlyph, ready, false, true));
        assert!(!kind_needs_general_fallback(RunKind::LcdOutlineGlyph, ready, true, true));
        assert!(kind_needs_general_fallback(RunKind::Other, ready, true, true));
        assert!(kind_needs_general_fallback(RunKind::Unknown, ready, true, true));

        // Only shadow ready does not cover Rect or LcdGlyph.
        let mut shadow_only = [false; PINNED_SLOTS];
        shadow_only[crate::variant::PINNED_SLOT_SHADOW] = true;
        let r_sh = conservative_ready_mask(shadow_only, false, (false, false, false));
        assert!(!kind_needs_general_fallback(RunKind::Shadow, r_sh, false, false));
        assert!(kind_needs_general_fallback(RunKind::Rect, r_sh, false, false));
        assert!(kind_needs_general_fallback(RunKind::LcdGlyph, r_sh, false, true));
        assert!(!kind_needs_general_fallback(RunKind::LcdGlyph, r_sh, true, true));
        assert!(kind_needs_general_fallback(RunKind::LcdOutlineGlyph, r_sh, true, true));

        // RUNE_PINNED=off clears every slot.
        let off = conservative_ready_mask(all, true, (false, false, false));
        assert_eq!(off, [false; PINNED_SLOTS]);
        assert!(kind_needs_general_fallback(RunKind::RectFast, off, false, false));

        // Fast-path block drops RectFast when Rect (k0) is absent.
        all[crate::variant::PINNED_SLOT_RECT] = false;
        let blocked = conservative_ready_mask(all, false, (false, true, false));
        assert!(kind_needs_general_fallback(RunKind::RectFast, blocked, false, false));
    }

    #[test]
    fn flatten_instance_spatial_handles_offset_opacity_clip_chain_identity_and_unknown() {
        let nodes = [
            SpatialNode::IDENTITY,
            SpatialNode {
                offset: [10.0, -4.0],
                opacity: 0.5,
                meta: 2 << 8,
                clip: [0.0, 20.0, 200.0, 100.0],
                fade: [0; 4],
            },
            SpatialNode {
                offset: [0.0, 0.0],
                opacity: 1.0,
                meta: 0,
                clip: [5.0, 10.0, 150.0, 80.0],
                fade: [0; 4],
            },
        ];
        let mut r = Instance {
            rect: [12.0, 40.0, 20.0, 20.0],
            fill: [1.0, 0.0, 1.0, 1.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(1);
        assert!(instance_has_spatial_id(&r));
        flatten_instance_spatial(&mut r, &nodes);
        assert!(!instance_has_spatial_id(&r));
        assert_eq!(r.spatial_id(), 0);
        assert_eq!(r.rect, [22.0, 36.0, 20.0, 20.0]);
        assert_eq!(r.clip, [5.0, 20.0, 150.0, 80.0]);
        assert_eq!(r.fill, [0.5, 0.0, 0.5, 0.5]);

        // Identity-only / missing node simply clears spatial_id to 0.
        let mut id = Instance {
            rect: [4.0, 8.0, 10.0, 10.0],
            fill: [1.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(1);
        flatten_instance_spatial(&mut id, &[]);
        assert_eq!(id.spatial_id(), 0);
        assert_eq!(id.rect, [4.0, 8.0, 10.0, 10.0]);
        assert_eq!(id.clip, NO_CLIP);

        // Raw-tagged unknown kind (low nibble 15) has its spatial tag stripped.
        let mut unk = Instance {
            params: [0.0, f32::from_bits(SPATIAL_PARAMS_TAG | (3 << 4) | 15), 0.0, 0.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        assert!(instance_has_spatial_id(&unk));
        flatten_instance_spatial(&mut unk, &nodes);
        assert!(!instance_has_spatial_id(&unk));
        assert_eq!(unk.params[1], 15.0);
    }
}
