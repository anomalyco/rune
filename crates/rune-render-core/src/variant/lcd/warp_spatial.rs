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
//! 2. Checks every required `RunKind`'s specific pinned slot at **pass** granularity (tracking
//!    `Kind::Layer`..`Kind::LayerEnd` depth so offscreen layers, which render grayscale, do not
//!    rely on the window-only `glyph_lcd_atlas` pipeline; honoring `RUNE_PINNED=off` and spatial
//!    fast-path blocks).
//! 3. Lazily compiles outline-free Classic `shader.wgsl` against the renderer's layout when a
//!    general fallback is needed, a runtime WGSL compiler is registered (never caching `None`
//!    merely because no compiler was registered yet), and **no** instance in the frame (tagged or
//!    untagged) is a Windfoil-only record (`OutlineGlyph`, `LcdOutlineGlyph`, or uncovered
//!    `LcdGlyph` whose 3-texel `lcd_mask` Classic cannot sample) that would lose fidelity under
//!    the Classic base pipeline.
//! 4. Falls back to CPU-flattening nonzero `spatial_id` instances to `spatial_id = 0` (exact
//!    offset translation, opacity scaling, and up-to-4-hop clip/fade composition) whenever Classic
//!    cannot be used or the frame uses extra formats or additive `Blend::PlusLighter` layers.
//! 5. Retains the unflattened source instances on spatial WARP frames so a later
//!    `set_spatial_nodes()` without `prepare` re-flattens and stages updated geometry, and a later
//!    `add_format()` / `add_layer_target_format()` / `set_format()` without `prepare` immediately
//!    flattens tagged geometry (including chunk-mode frames) before drawing on the secondary
//!    format.

#![forbid(unsafe_code)]

use crate::draw::{RunKind, RunPipeline};
use crate::variant::{
    PINNED_SLOT_GLYPH, PINNED_SLOT_IMAGE_FAST, PINNED_SLOT_RECT_FAST, PINNED_SLOT_RECT_OPAQUE,
    PINNED_SLOTS,
};
use crate::{
    Blend, Instance, Kind, MAX_SPATIAL_NODES, SPATIAL_PARAMS_MASK, SPATIAL_PARAMS_TAG, SpatialNode,
};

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
/// pipeline under `(ready, pass_has_lcd_atlas, pass_is_lcd)` without hitting the general base
/// pipeline.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[inline]
pub(crate) const fn kind_needs_general_fallback(
    kind: RunKind,
    ready: [bool; PINNED_SLOTS],
    pass_has_lcd_atlas: bool,
    pass_is_lcd: bool,
) -> bool {
    match kind.pipeline(ready, pass_is_lcd) {
        RunPipeline::General => true,
        RunPipeline::Lcd => match kind {
            RunKind::LcdGlyph => !pass_has_lcd_atlas && !ready[PINNED_SLOT_GLYPH],
            RunKind::LcdOutlineGlyph => !ready[PINNED_SLOT_GLYPH],
            _ => true,
        },
        _ => false,
    }
}

/// Returns `true` when `kind` requires Windfoil (`outline.wgsl` curves or 3-texel `lcd_mask`) and
/// is not covered by a specialized Windfoil-capable pipeline (`glyph_lcd_atlas` on a root LCD pass
/// or `PINNED_SLOT_GLYPH`), so routing the pass's base pipeline to outline-free Classic
/// `shader.wgsl` would misrender it—even if the instance itself has `spatial_id == 0`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[inline]
pub(crate) const fn kind_incompatible_with_classic_base(
    kind: RunKind,
    ready: [bool; PINNED_SLOTS],
    pass_has_lcd_atlas: bool,
    pass_is_lcd: bool,
) -> bool {
    match kind {
        RunKind::OutlineGlyph | RunKind::LcdOutlineGlyph => !ready[PINNED_SLOT_GLYPH],
        RunKind::LcdGlyph => !(pass_is_lcd && pass_has_lcd_atlas) && !ready[PINNED_SLOT_GLYPH],
        _ => false,
    }
}

/// Summary of pass-level WARP spatial fallback requirements across an instance stream.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScanSummary {
    /// At least one tagged (`spatial_id != 0`) instance requires a general base pipeline.
    pub(crate) needs_general: bool,
    /// At least one instance (tagged or untagged) would lose Windfoil outline/`lcd_mask`
    /// semantics if the pass's base pipeline were switched to outline-free Classic.
    pub(crate) any_classic_incompatible: bool,
    /// Frame contains an additive `Blend::PlusLighter` layer marker.
    pub(crate) has_additive: bool,
    /// Frame contains any `Kind::Layer` or `Kind::LayerEnd` marker.
    pub(crate) has_layers: bool,
}

impl ScanSummary {
    /// Returns `(force_flatten, needs_fallback)` given `has_extra_formats` and
    /// `layer_format_differs`.
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    #[inline]
    pub(crate) const fn resolve(
        self,
        has_extra_formats: bool,
        layer_format_differs: bool,
    ) -> (bool, bool) {
        let force_flatten = (self.needs_general && self.any_classic_incompatible)
            || self.has_additive
            || has_extra_formats
            || (self.has_layers && layer_format_differs);
        (force_flatten, self.needs_general || force_flatten)
    }
}

/// Scans `instances` in painter order tracking `Kind::Layer`..`Kind::LayerEnd` depth so window
/// LCD atlas readiness only applies at root (`layer_depth == 0`), matching `Renderer::draw_pipeline`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn scan_instances_requirements(
    instances: &[Instance],
    ready: [bool; PINNED_SLOTS],
    root_has_lcd_atlas: bool,
    root_is_lcd: bool,
) -> ScanSummary {
    let mut out = ScanSummary::default();
    let mut layer_depth = 0usize;
    for inst in instances {
        let pass_depth = match inst.kind() {
            Some(Kind::Layer) => {
                out.has_layers = true;
                if inst.layer_blend() == Blend::PlusLighter {
                    out.has_additive = true;
                }
                let parent_depth = layer_depth;
                layer_depth += 1;
                parent_depth
            }
            Some(Kind::LayerEnd) => {
                out.has_layers = true;
                layer_depth = layer_depth.saturating_sub(1);
                continue;
            }
            _ => layer_depth,
        };
        let kind = RunKind::of(inst);
        let pass_is_lcd = root_is_lcd && pass_depth == 0;
        let pass_has_lcd_atlas = root_has_lcd_atlas && pass_depth == 0;
        if !out.any_classic_incompatible
            && kind_incompatible_with_classic_base(kind, ready, pass_has_lcd_atlas, pass_is_lcd)
        {
            out.any_classic_incompatible = true;
        }
        if instance_has_spatial_id(inst)
            && !out.needs_general
            && kind_needs_general_fallback(kind, ready, pass_has_lcd_atlas, pass_is_lcd)
        {
            out.needs_general = true;
        }
    }
    out
}

/// Builds the conservative draw-time pinned readiness mask used at `prepare` time to decide
/// whether a WARP spatial frame needs Classic or CPU-flatten fallback.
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
    ready[crate::variant::PINNED_SLOT_GRADIENT] = false;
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
    /// Whether the currently prepared frame explicitly selected the cached Classic base pipeline
    /// (prevents a cached Classic pipeline from leaking into later frames that do not need it and
    /// may contain uncovered untagged Windfoil-only glyphs).
    pub(crate) use_classic_current_frame: bool,
    /// Unflattened source instances retained for spatial WARP frames so `set_spatial_nodes()`
    /// and post-`prepare` `add_format()` / `set_format()` can re-flatten without another `prepare`.
    raw_instances: Vec<Instance>,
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

    #[inline]
    pub(crate) fn begin_prepare(&mut self) {
        self.flattened_current_frame = false;
        self.has_nonzero_spatial_ids = false;
        self.use_classic_current_frame = false;
    }

    #[inline]
    fn clear_raw(&mut self) {
        self.raw_instances.clear();
        if self.raw_instances.capacity() > 4096 {
            self.raw_instances.shrink_to_fit();
        }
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
        let has_compiler = {
            #[cfg(feature = "dx12-backend")]
            { rune_gpu::dx12::shader::wgsl_compiler().is_some() }
            #[cfg(not(feature = "dx12-backend"))]
            { false }
        };
        if !has_compiler {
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
                Blend::SourceOver,
            )
        })
        .ok()
        .map(|(_, p)| p);
        let ok = built.is_some();
        self.pinned_building.warp.classic_general = Some((self.format, built));
        ok
    }

    /// Prepares Windows DX12 WARP spatial-node protection for a flat `prepare_inner_impl` frame.
    /// Returns `Some(flattened)` when instances must be uploaded with `spatial_id = 0`.
    pub(crate) fn prepare_warp_spatial_flat(
        &mut self,
        device: &rune_gpu::Device,
        instances: &[Instance],
    ) -> Option<Vec<Instance>> {
        self.pinned_building.warp.begin_prepare();
        if !self.avoid_warp_uber_for_spatial() {
            self.pinned_building.warp.clear_raw();
            return None;
        }
        // Keep even non-spatial Frame 1 draws (such as headless clip-fade renders) off the
        // monolithic Windfoil uber shader by waiting for the smaller precompiled pinned DXBC PSOs.
        if !instances.is_empty() && !Self::warp_pinned_off() {
            self.ensure_warp_pinned_ready(device);
        }
        let has_nz = instances.iter().any(instance_has_spatial_id);
        self.pinned_building.warp.has_nonzero_spatial_ids = has_nz;
        if has_nz {
            self.pinned_building.warp.raw_instances.clear();
            self.pinned_building.warp.raw_instances.extend_from_slice(instances);
        } else {
            self.pinned_building.warp.clear_raw();
        }
        if !has_nz && !self.uploads.has_active_spatial_nodes() {
            return None;
        }
        let (ready, has_lcd_atlas) = self.warp_ready_and_atlas();
        let summary = scan_instances_requirements(instances, ready, has_lcd_atlas, self.lcd_frame);
        let (force_flatten, needs_general) =
            summary.resolve(!self.extra.is_empty(), self.layer_format() != self.format);
        if !needs_general {
            return None;
        }
        if !force_flatten && self.ensure_warp_classic_general(device) {
            self.pinned_building.warp.use_classic_current_frame = true;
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
        self.pinned_building.warp.use_classic_current_frame = false;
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
    pub(crate) fn prepare_warp_spatial_chunks_needs_flatten(
        &mut self,
        device: &rune_gpu::Device,
        chunks: &[crate::DrawChunkRef<'_>],
    ) -> bool {
        self.pinned_building.warp.begin_prepare();
        if !self.avoid_warp_uber_for_spatial() {
            self.pinned_building.warp.clear_raw();
            return false;
        }
        if !Self::warp_pinned_off() && chunks.iter().any(|c| !c.instances.is_empty()) {
            self.ensure_warp_pinned_ready(device);
        }
        let has_nz = chunks
            .iter()
            .any(|c| c.spatial_id != 0 || c.instances.iter().any(instance_has_spatial_id));
        self.pinned_building.warp.has_nonzero_spatial_ids = has_nz;
        if !has_nz {
            self.pinned_building.warp.clear_raw();
            if !self.uploads.has_active_spatial_nodes() {
                return false;
            }
        }
        let (ready, has_lcd_atlas) = self.warp_ready_and_atlas();
        let mut combined = ScanSummary::default();
        for c in chunks {
            let s = scan_instances_requirements(c.instances, ready, has_lcd_atlas, self.lcd_frame);
            combined.needs_general |= s.needs_general;
            combined.any_classic_incompatible |= s.any_classic_incompatible;
            combined.has_additive |= s.has_additive;
            combined.has_layers |= s.has_layers;
        }
        let (force_flatten, needs_general) =
            combined.resolve(!self.extra.is_empty(), self.layer_format() != self.format);
        let used_classic = needs_general && !force_flatten && self.ensure_warp_classic_general(device);
        let stay_chunked = !needs_general || used_classic || !has_nz;
        if stay_chunked {
            self.pinned_building.warp.use_classic_current_frame = used_classic;
            if has_nz {
                self.pinned_building.warp.raw_instances.clear();
                for c in chunks {
                    self.pinned_building.warp.raw_instances.extend_from_slice(c.instances);
                }
            }
            return false;
        }
        true
    }

    /// Handles a `set_spatial_nodes()` update without an intervening `prepare`: re-flattens an
    /// already-flattened frame, or re-checks unflattened pinned coverage against the updated
    /// `spatial_fast_path_blocks` and enables Classic (when already cached and compatible) or
    /// flattens immediately if coverage was invalidated.
    pub(crate) fn on_warp_spatial_nodes_changed(&mut self) {
        if self.pinned_building.warp.flattened_current_frame {
            self.reflatten_warp_spatial_now(None);
            return;
        }
        if !self.avoid_warp_uber_for_spatial()
            || !self.pinned_building.warp.has_nonzero_spatial_ids
            || self.pinned_building.warp.raw_instances.is_empty()
        {
            return;
        }
        let (ready, has_lcd_atlas) = self.warp_ready_and_atlas();
        let summary = scan_instances_requirements(
            &self.pinned_building.warp.raw_instances,
            ready,
            has_lcd_atlas,
            self.lcd_frame,
        );
        let (force_flatten, needs_general) =
            summary.resolve(!self.extra.is_empty(), self.layer_format() != self.format);
        if !needs_general {
            return;
        }
        if !force_flatten && self.pinned_building.warp.classic_for(self.format).is_some() {
            self.pinned_building.warp.use_classic_current_frame = true;
            return;
        }
        self.pinned_building.warp.use_classic_current_frame = false;
        self.reflatten_warp_spatial_now(None);
    }

    /// Whether a post-`prepare` `add_format`, `add_layer_target_format`, or `set_format` must
    /// immediately flatten retained spatial instances before drawing on a secondary format.
    #[inline]
    pub(crate) fn warp_needs_reflatten_on_format_change(&self) -> bool {
        self.avoid_warp_uber_for_spatial()
            && !self.pinned_building.warp.flattened_current_frame
            && !self.pinned_building.warp.raw_instances.is_empty()
    }

    /// Re-flattens retained `raw_instances` against the current spatial node table, stages them
    /// into `self.instances`, deactivates chunk mode and compact glyphs, and rebuilds batches.
    ///
    /// Called on Windows DX12 WARP when `set_spatial_nodes()` updates an already-flattened frame
    /// or when `add_format()` / `add_layer_target_format()` / `set_format()` registers a new
    /// target format while tagged geometry is live.
    pub(crate) fn reflatten_warp_spatial_now(&mut self, device: Option<&rune_gpu::Device>) {
        if !self.avoid_warp_uber_for_spatial()
            || self.pinned_building.warp.raw_instances.is_empty()
            || self.count == 0
        {
            return;
        }
        let Some(staging) = self.uploads.staging.clone() else {
            return;
        };
        let dev = device.cloned().or_else(|| self.uploads.device.clone());
        let mut scratch = std::mem::take(&mut self.pinned_building.warp.flat_scratch);
        scratch.clear();
        scratch.extend_from_slice(&self.pinned_building.warp.raw_instances);
        let nodes = self.uploads.active_spatial_nodes();
        for inst in &mut scratch {
            flatten_instance_spatial(inst, nodes);
        }
        if crate::upload::flat_layers::can_flatten_layers(false)
            && crate::upload::flat_layers::has_layer_marker(&scratch)
        {
            let mut tmp = std::mem::take(&mut self.uploads.lists);
            let mut scopes = std::mem::take(&mut self.uploads.flat_layer_scopes);
            crate::upload::flat_layers::flatten_layers_into(
                &scratch,
                self.fade_stops,
                &mut tmp,
                &mut scopes,
            );
            scratch.clear();
            scratch.extend_from_slice(&tmp);
            tmp.clear();
            self.uploads.lists = tmp;
            self.uploads.flat_layer_scopes = scopes;
        }
        self.uploads.deactivate_chunks();
        let unsubmitted = self.uploads.unsubmitted_flush.load(std::sync::atomic::Ordering::Acquire)
            || self.uploads.outstanding_encoders.load(std::sync::atomic::Ordering::Acquire) > 0;
        if let Some(dev) = dev.as_ref() {
            let _ = self.instances.ensure_or_recreate(dev, scratch.len(), unsubmitted);
        }
        let bytes: &[u8] = bytemuck::cast_slice(&scratch);
        if self.instances.buffer().size() < bytes.len() as u64 {
            self.pinned_building.warp.return_flat_scratch(scratch);
            return;
        }
        staging.write_buffer(self.instances.buffer(), 0, bytes);
        self.forget_instances();
        self.uploads.next = None;
        self.uploads.next_prefix = None;
        self.count = scratch.len() as u32;
        self.batch(&scratch);
        let (_, vp) = self.target_frame(None);
        self.ground =
            crate::draw::ground::ground_of(scratch.first(), (vp[0], vp[1]), self.srgb_blend);
        self.pinned_building.warp.has_nonzero_spatial_ids = false;
        self.pinned_building.warp.flattened_current_frame = true;
        self.pinned_building.warp.use_classic_current_frame = false;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.pinned_building.warp.flatten_count =
                self.pinned_building.warp.flatten_count.saturating_add(1);
        }
        self.pinned_building.warp.return_flat_scratch(scratch);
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

    /// Test-only: whether the currently prepared frame selected the cached Classic base pipeline.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn uses_warp_classic_current_frame(&self) -> bool {
        self.pinned_building.warp.use_classic_current_frame
    }
}

#[cfg(test)]
mod tests {
    use bytemuck::Zeroable as _;

    use super::*;
    use rune_paint::{KIND_GLYPH, KIND_GRADIENT, KIND_RECT, LayerSpec, NO_CLIP, SPATIAL_PARAMS_TAG, shader_consts};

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

        let mut shadow_only = [false; PINNED_SLOTS];
        shadow_only[crate::variant::PINNED_SLOT_SHADOW] = true;
        let r_sh = conservative_ready_mask(shadow_only, false, (false, false, false));
        assert!(!kind_needs_general_fallback(RunKind::Shadow, r_sh, false, false));
        assert!(kind_needs_general_fallback(RunKind::Rect, r_sh, false, false));
        assert!(kind_needs_general_fallback(RunKind::LcdGlyph, r_sh, false, true));
        assert!(!kind_needs_general_fallback(RunKind::LcdGlyph, r_sh, true, true));
        assert!(kind_needs_general_fallback(RunKind::LcdOutlineGlyph, r_sh, true, true));

        let off = conservative_ready_mask(all, true, (false, false, false));
        assert_eq!(off, [false; PINNED_SLOTS]);
        assert!(kind_needs_general_fallback(RunKind::RectFast, off, false, false));

        all[crate::variant::PINNED_SLOT_RECT] = false;
        let blocked = conservative_ready_mask(all, false, (false, true, false));
        assert!(kind_needs_general_fallback(RunKind::RectFast, blocked, false, false));
    }

    #[test]
    fn scan_checks_untagged_outlines_and_layer_depth_lcd_readiness() {
        let mut no_k2 = [true; PINNED_SLOTS];
        no_k2[PINNED_SLOT_GLYPH] = false;
        no_k2 = conservative_ready_mask(no_k2, false, (false, false, false));

        let untagged_outline = Instance {
            rect: [0.0, 0.0, 10.0, 12.0],
            radii: [0.0, 10.0, 1.0, 1.0],
            border: [0.0, 0.0, 0.0, shader_consts::OUTLINE_MODE_RGB as f32],
            params: [0.0, KIND_GLYPH, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        let tagged_rect = Instance {
            rect: [0.0, 0.0, 10.0, 10.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(1);
        let tagged_grad = Instance {
            rect: [0.0, 0.0, 10.0, 10.0],
            params: [0.0, KIND_GRADIENT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(1);
        let tagged_lcd = Instance {
            rect: [0.0, 0.0, 5.0, 12.0],
            radii: [1.0, 0.0, 0.0, 0.0],
            params: [0.0, KIND_GLYPH, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        }
        .with_spatial_id(1);

        // Untagged outline + tagged Rect with k0 ready: Classic not needed -> no flatten.
        let s1 = scan_instances_requirements(&[untagged_outline, tagged_rect], no_k2, true, true);
        assert_eq!(s1.resolve(false, false), (false, false));

        // Untagged outline + tagged Gradient with !k2: Classic would break outline -> force flatten.
        let s2 = scan_instances_requirements(&[untagged_outline, tagged_grad], no_k2, true, true);
        assert_eq!(s2.resolve(false, false), (true, true));

        // Tagged LcdGlyph at root with lcd_atlas ready and !k2 -> covered by glyph_lcd_atlas.
        let s3 = scan_instances_requirements(&[tagged_lcd], no_k2, true, true);
        assert_eq!(s3.resolve(false, false), (false, false));

        // Same tagged LcdGlyph inside a non-additive offscreen layer (grayscale) with !k2 ->
        // window lcd_atlas is not bound inside layers, so force flatten!
        let layer_scene = [
            Instance::begin_layer([0.0, 0.0, 40.0, 40.0], NO_CLIP, LayerSpec::default()),
            tagged_lcd,
            Instance::end_layer(),
        ];
        let s4 = scan_instances_requirements(&layer_scene, no_k2, true, true);
        assert_eq!(s4.resolve(false, false), (true, true));

        // Tagged LcdGlyph at root when lcd_atlas is None and !k2 -> force flatten (not Classic).
        let s5 = scan_instances_requirements(&[tagged_lcd], no_k2, false, true);
        assert_eq!(s5.resolve(false, false), (true, true));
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
