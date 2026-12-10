//! Bounded painter scopes. The ordinary path retains its instance buffer, batches and pass;
//! only scopes requiring isolation acquire a target. Scope records are also compositor fences.
use super::*;

pub mod affine;
pub mod bindings;
pub mod descriptor;
pub mod encode;
pub mod mask;
pub mod motion_blur;
pub mod scroll_fade_blur;
pub mod plan;
pub mod policy;
pub mod rest;
pub mod scan;
pub mod slab;
pub mod tiles;
pub use policy::*;
use scan::PlanGuard;
use bindings::PageBindings;
use descriptor::DescriptorCommit;
pub use tiles::{can_tile_cache_bounds, tiled_cache_resident};
pub use plan::is_scissor_clip;
#[cfg(any(target_os = "windows", any(test, feature = "test-hooks")))]
pub use plan::isolated_surfaces;
pub use plan::{Describe, Disposition, Held, Kept, Layer, Move, Planned, Planner, Pools, hide_unclosed};

pub struct Layers {
    pub plan: Vec<Layer>,
    /// What each layer does this frame, and the moves the target pools take to get there.
    pub planner: Planner,
    pub targets: Vec<Option<Target>>,
    pub retained: Vec<Target>,
    pub tiled: tiles::TiledLayers,
    /// Targets no layer drew into this frame (a menu closed, a layer's place in the plan moved),
    /// kept for the next layer of their size: opening a menu or a popover again makes no texture.
    pub spare: Vec<Target>,
    pub stack: Vec<usize>,
    pub pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>, pub blend_pipelines: Vec<(wgpu::TextureFormat, BlendMode, wgpu::RenderPipeline)>,
    pub affine: Option<affine::AffinePipelines>, pub mask: Option<mask::MaskPipelines>,
    pub motion_blur: Option<motion_blur::MotionBlurPipelines>,
    pub scroll_fade_blur: scroll_fade_blur::ScrollFadeBlurState,
    pub additive: Option<(wgpu::RenderPipeline, wgpu::RenderPipeline)>,
    pub blur: Option<layer_blur::Pipeline>,
    pub element_shaders: Option<element_shader::Cache>,
    pub sync_element_shaders: bool,
    pub pending_shaders: Vec<element_shader::ElementShaderDraw>, pub pending_masks: Vec<mask::LayerMaskDraw>,
    pub pending_motion_blurs: Vec<motion_blur::LayerMotionBlurDraw>,
    pub pending_scroll_fade_blurs: Vec<scroll_fade_blur::LayerScrollFadeBlurDraw>,
    pub pending_backdrop_filters: Vec<backdrop_blur::BackdropFilterDraw>,
    pub viewport: (u32, u32),
    pub slabs: slab::LayerSlabs,
    pub page_bindings: PageBindings,
    pub allocations: u64,
    /// The atlas and outline texture generation: every target's base bind group names the
    /// generation it was made against, and a parked target is bound again only when a layer takes
    /// it in a later one.
    pub bindings: u64,
    /// Monotonic counters bumped when glyph/outline or image atlas texels mutate, invalidating
    /// implicit frame-to-frame reuse of unchanged isolated layer targets.
    pub atlas_content_gen: u64,
    pub image_content_gen: u64,
    /// Monotonic counter incremented in `Renderer::before_submit` so pipelined frames can confirm
    /// that a target's prior `encode_layers_timed` pass was submitted in queue order.
    pub submit_gen: std::sync::atomic::AtomicU64,
    /// Monotonic counter incremented when an encoder carrying an uncached layer pass drops
    /// unsubmitted, failing closed even if another encoder submits later.
    pub encode_drop_gen: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub cache_budget: u64,
    pub budget_sync: BudgetSync,
    pub frame_stamp: u64,
    /// Set by `prepare_layers` when any isolated layer has `Disposition::Render { cache: Some(_), .. }`
    /// and cleared once `encode_layers_timed` populates it.
    pub cache_render_pending: std::sync::atomic::AtomicBool,
    /// Formats explicitly registered via `add_format` / `set_format` (separate from internal layers).
    pub explicit_formats: Vec<wgpu::TextureFormat>,
    /// True once a non-8-bit (HDR / 10-bit) secondary format was registered via `add_format`.
    pub secondary_hdr: bool,
    /// Prepared non-in-place layer hazards for spatial GPU partial-damage checks.
    pub hazards: super::damaged::LayerHazards,
    /// Sorted, disjoint inclusive `(begin, end)` ranges of top-level (`parent.is_none()`) layer
    /// scopes from the last well-formed `prepare_layers` scan.
    pub top_scopes: Vec<(u32, u32)>,
    /// Snapshot of renderer/stream inputs `plan` was built against (`None` if empty or unclosed).
    pub plan_guard: Option<PlanGuard>,
    pub descriptor_commit: DescriptorCommit,
    /// Test-only: the most bytes of live targets and their blur scratches a frame has held at once.
    #[cfg(any(test, feature = "test-hooks"))]
    pub peak: u64,
    /// Test-only: how many times a target's base bind group has been made again.
    #[cfg(any(test, feature = "test-hooks"))]
    pub binds: u64,
    /// Test-only: how many per-target image or secondary glyph page bind groups were created.
    #[cfg(any(test, feature = "test-hooks"))]
    pub page_binds: u64,
    /// Test-only: how many times `prepare_layers` ran.
    #[cfg(any(test, feature = "test-hooks"))]
    pub prepares: u64,
    /// Test-only: how many times `prepare_layers` scanned only cached top-level layer scopes.
    #[cfg(any(test, feature = "test-hooks"))]
    pub scoped_scans: u64,
}

impl Layers {
    #[inline]
    pub fn has_targets(&self) -> bool {
        !self.retained.is_empty() || self.targets.iter().any(Option::is_some) || self.tiled.has_targets() || self.scroll_fade_blur.has_targets()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn has_any_targets(&self) -> bool {
        self.has_targets() || !self.spare.is_empty()
    }

    /// Drops retained `wgpu::ShaderModule` handles held by lazy layer effect pipeline caches
    /// while keeping compiled `RenderPipeline`s and uniform slabs warm.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn drop_effect_shader_modules(&mut self) {
        if let Some(a) = &mut self.affine { a.drop_shader_module(); }
        if let Some(m) = &mut self.mask { m.drop_shader_module(); }
        if let Some(mb) = &mut self.motion_blur { mb.drop_shader_module(); }
        if let Some(sfb) = &mut self.scroll_fade_blur.pipelines { sfb.drop_shader_modules(); }
    }

    #[inline]
    pub fn plan_is_empty(&self) -> bool { self.plan.is_empty() }

    pub fn binding_generation(&self) -> u64 {
        self.bindings
    }

    pub fn note_explicit_format(&mut self, f: wgpu::TextureFormat) { if !self.explicit_formats.contains(&f) { self.explicit_formats.push(f); } }
    #[inline]
    pub fn is_explicit_format(&self, f: wgpu::TextureFormat) -> bool { self.explicit_formats.contains(&f) }

    /// Advances `frame_stamp` on loop-only frames that skip `prepare_layers`, so unshown
    /// `El::cache` targets in `retained` still age out during sustained animation while live
    /// targets keep a fresh stamp and receive their full grace if hidden later.
    #[inline]
    pub fn tick_retained_age(&mut self) {
        if !self.retained.is_empty() || !self.tiled.retained.is_empty() {
            self.frame_stamp += 1;
            for t in self.targets.iter_mut().flatten().chain(self.tiled.active_targets_mut()) {
                t.last_used = self.frame_stamp;
            }
        }
    }

    /// Whether every group of the frame lands where its instances say: drawn straight into its
    /// parent's pass, or into a target composited back at its own place, neither turned, blurred,
    /// nor shaded by a custom element shader, so a changed instance changes only the pixels its
    /// bounds cover (`Renderer::redraws_in_place`).
    pub fn in_place(&self) -> bool {
        self.plan.iter().enumerate().all(|(i, l)| match self.planner.dispositions.get(i) {
            Some(Disposition::Inline | Disposition::Skip | Disposition::Tiled { .. }) | None => true,
            Some(Disposition::ScrollFadeBlur { .. }) => false,
            Some(Disposition::Render { .. } | Disposition::Cached { .. }) => {
                l.turn.is_none() && !l.free && l.blur == 0.0 && l.shader.is_none() && l.mask.is_none() && l.motion_blur.is_none()
            }
        })
    }

    /// Whether a newly allocated `El::cache` target (`Disposition::Render { cache: Some(_), .. }`)
    /// is still awaiting its initial `encode_layers_timed` pass this frame.
    pub fn has_pending_cache_renders(&self) -> bool {
        self.cache_render_pending.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Cached top-level `(begin, end)` layer scopes when `plan` matches `instance_len` and is live.
    #[inline]
    pub fn top_scopes_for(&self, instance_len: usize) -> Option<&[(u32, u32)]> {
        (!self.plan.is_empty() && self.plan_guard.is_some_and(|g| g.instance_len == instance_len))
            .then_some(self.top_scopes.as_slice())
    }

    /// Test-only: notes the peak of the bytes this frame holds live, targets and blur scratches
    /// alike, so a test can pin it against the peak dev held.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn watch_peak(&mut self) {
        let bytes: u64 = self.targets.iter().flatten().chain(&self.retained).chain(&self.spare).chain(self.tiled.all_targets())
            .map(Renderer::target_bytes).sum();
        self.peak = self.peak.max(bytes);
    }

    /// Test-only: the most live target bytes the last frame held at once.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn peak_bytes(&self) -> u64 { self.peak }

    /// Test-only: the planned edges `[x0, y0, x1, y1]` of layer `index`.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn plan_edges(&self, index: usize) -> [f32; 4] { self.plan[index].edges }

    /// Clears stale unsubmitted encode tokens on every active target (including hidden or
    /// ancestor-skipped ones) so an unrelated later `before_submit` cannot confirm a held or
    /// dropped encoder.
    #[inline]
    pub fn clear_unsubmitted_render_reuse(&mut self, submit_gen: u64) {
        for t in self.targets.iter_mut().flatten() {
            if t.encoded_submit_gen.load(std::sync::atomic::Ordering::Acquire) >= submit_gen {
                t.encoded.store(false, std::sync::atomic::Ordering::Release);
                t.encoded_submit_gen.store(0, std::sync::atomic::Ordering::Release);
                t.encoded_drop_gen.store(0, std::sync::atomic::Ordering::Release);
            }
        }
    }
}

impl Default for Layers {
    fn default() -> Self {
        Self {
            plan: Vec::new(),
            planner: Planner::default(),
            targets: Vec::new(),
            retained: Vec::new(),
            tiled: tiles::TiledLayers::default(),
            spare: Vec::new(),
            stack: Vec::new(),
            pipelines: Vec::new(),
            blend_pipelines: Vec::new(),
            affine: None,
            mask: None,
            motion_blur: None,
            scroll_fade_blur: scroll_fade_blur::ScrollFadeBlurState::default(),
            additive: None,
            blur: None,
            element_shaders: None,
            sync_element_shaders: false,
            pending_shaders: Vec::new(),
            pending_masks: Vec::new(),
            pending_motion_blurs: Vec::new(),
            pending_scroll_fade_blurs: Vec::new(),
            pending_backdrop_filters: Vec::new(),
            viewport: (0, 0),
            slabs: slab::LayerSlabs::default(),
            page_bindings: PageBindings::default(),
            allocations: 0,
            bindings: 0,
            atlas_content_gen: 1,
            image_content_gen: 1,
            submit_gen: std::sync::atomic::AtomicU64::new(1),
            encode_drop_gen: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1)),
            cache_budget: DEFAULT_CACHE_BUDGET,
            budget_sync: BudgetSync::Default(DEFAULT_CACHE_BUDGET),
            frame_stamp: 0,
            cache_render_pending: std::sync::atomic::AtomicBool::new(false),
            explicit_formats: Vec::new(),
            secondary_hdr: false,
            hazards: super::damaged::LayerHazards::default(),
            top_scopes: Vec::new(),
            plan_guard: None,
            descriptor_commit: DescriptorCommit::default(),
            #[cfg(any(test, feature = "test-hooks"))]
            peak: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            binds: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            page_binds: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            prepares: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            scoped_scans: 0,
        }
    }
}

pub struct Target {
    pub identity: u64,
    pub composite_parent: Option<u64>,
    pub composite_slab_gen: u64,
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub slab_slot: slab::SlabSlot,
    pub slab_gen: u64,
    pub composite: wgpu::BindGroup,
    pub base: wgpu::BindGroup,
    /// On-demand bind groups for the image pages this target's own instances draw, indexed by page;
    /// pages not drawn by this target stay `None`.
    pub images: Vec<Option<wgpu::BindGroup>>,
    /// On-demand bind groups for secondary glyph atlas pages (`page - 1`) this target's own
    /// instances draw, indexed by secondary page; unused pages stay `None`.
    pub glyphs: Vec<Option<wgpu::BindGroup>>,
    /// Sparse `(page_index, version)` pairs for every currently `Some` slot in `images`.
    pub bound_images: Vec<(usize, u64)>,
    /// Sparse `(page_index, version)` pairs for every currently `Some` slot in `glyphs`.
    pub bound_glyphs: Vec<(usize, u64)>,
    /// Deduplicated image page indices drawn directly into this target in the current frame.
    pub needed_images: Vec<usize>,
    /// Deduplicated secondary glyph page indices drawn directly into this target in the current frame.
    pub needed_glyphs: Vec<usize>,
    /// Deduplicated image page indices baked into this target's cached raster (`cache.is_some()`).
    pub cached_images: Vec<usize>,
    pub blur: Option<layer_blur::Scratch>,
    pub shader: Option<element_shader::Scratch>,
    /// The node and signature of the cached content, if this target is kept.
    pub cache: Option<(u64, u64)>,
    pub last_used: u64,
    pub content_size: [f32; 2],
    /// The `Layers::bindings` generation the base bind group was made against.
    pub binding: u64,
    /// Content fingerprint of this target's last uncached render, whether `encode_layers_timed`
    /// has encoded it, its submission/loss/error epochs and image-page bitmask, and whether the
    /// current frame may reuse it without re-rendering.
    pub rendered_sig: Option<scan::LayerRenderSig>,
    pub rendered_image_mask: u64,
    pub encoded_lost_gen: u64,
    pub encoded_error_gen: u64,
    pub encoded: std::sync::atomic::AtomicBool,
    pub encoded_submit_gen: std::sync::atomic::AtomicU64,
    pub encoded_drop_gen: std::sync::atomic::AtomicU64,
    pub skip_render: bool,
    /// Test-only: the outline texture's height the base bind group was made against.
    #[cfg(any(test, feature = "test-hooks"))]
    pub outline_rows: u32,
}

impl Describe for Target {
    /// What the plan reads about it: its size, what it keeps and what it costs, with no handle.
    fn held(&self) -> Held {
        Held {
            size: [self.texture.width(), self.texture.height()],
            bytes: Renderer::target_bytes(self),
            cache: self.cache,
            last_used: self.last_used,
            content: self.content_size,
        }
    }
}

/// Resource/pass counters for diagnostics. The ordinary path creates no layer resources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerStats {
    pub targets: usize,
    pub bytes: u64,
    pub extra_passes: usize,
    pub allocations: u64,
}

pub fn union(a: &mut [f32; 4], b: [f32; 4]) {
    if b[2] <= b[0] || b[3] <= b[1] { return; }
    a[0] = a[0].min(b[0]); a[1] = a[1].min(b[1]);
    a[2] = a[2].max(b[2]); a[3] = a[3].max(b[3]);
}

impl Renderer {
    pub fn target_bytes(t: &Target) -> u64 {
        let mut bytes = u64::from(t.texture.width()) * u64::from(t.texture.height())
            * u64::from(t.texture.format().block_copy_size(None).unwrap());
        if let Some(blur) = &t.blur {
            bytes += blur.bytes();
        }
        if let Some(shader) = &t.shader {
            bytes += shader.bytes();
        }
        bytes
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn prepare_layers(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, instances: &[Instance], viewport: (u32, u32)) {
        self.prepare_layers_inner(device, queue, instances, viewport, false);
    }

    pub fn prepare_layers_inner(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, instances: &[Instance], viewport: (u32, u32), scoped_scan: bool) {
        let staging = self.uploads.staging(device, queue);
        self.layers.viewport = viewport;
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.layers.peak = 0;
            self.layers.prepares += 1;
        }
        let use_scoped = scoped_scan && self.layers.top_scopes_for(instances.len()).is_some();
        let before = self.layers.plan.len();
        for slot in &mut self.layers.targets {
            if slot.as_ref().is_some_and(|t| t.cache.is_some()) {
                self.layers.retained.push(slot.take().unwrap());
            }
        }
        self.layers.tiled.park_active_to_retained();
        self.layers.plan.clear();
        self.layers.stack.clear();
        if !self.layers.pending_shaders.is_sorted_by_key(|s| s.layer_instance) { self.layers.pending_shaders.sort_unstable_by_key(|s| s.layer_instance); }
        if !self.layers.pending_masks.is_sorted_by_key(|m| m.layer_instance) { self.layers.pending_masks.sort_unstable_by_key(|m| m.layer_instance); }
        if !self.layers.pending_motion_blurs.is_sorted_by_key(|m| m.layer_instance) { self.layers.pending_motion_blurs.sort_unstable_by_key(|m| m.layer_instance); }
        if !self.layers.pending_scroll_fade_blurs.is_sorted_by_key(|m| m.layer_instance) { self.layers.pending_scroll_fade_blurs.sort_unstable_by_key(|m| m.layer_instance); }
        if use_scoped {
            #[cfg(any(test, feature = "test-hooks"))]
            { self.layers.scoped_scans += 1; }
            for s in 0..self.layers.top_scopes.len() {
                let (begin, end) = self.layers.top_scopes[s];
                for index in begin as usize..=(end as usize).min(instances.len().saturating_sub(1)) {
                    self.scan_layer_instance(index, &instances[index], viewport, false);
                }
            }
        } else {
            self.layers.top_scopes.clear();
            for (index, i) in instances.iter().enumerate() { self.scan_layer_instance(index, i, viewport, true); }
        }
        let had_unclosed = !self.layers.stack.is_empty();
        debug_assert!(!use_scoped || !had_unclosed, "scoped layer scan encountered unclosed layer");
        hide_unclosed(&mut self.layers.plan, &mut self.layers.stack, instances.len());
        let isolate = self.check_layer_features(device);
        let bpp = u64::from(self.layer_format().block_copy_size(None).unwrap());
        if let Some(next) = step_budget_sync(&mut self.layers.budget_sync, self.layers.cache_budget, bpp) {
            self.layers.cache_budget = next;
        }
        let spare_cap = spare_bytes_for_bpp(bpp);
        while self.layers.targets.len() > self.layers.plan.len() {
            if let Some(t) = self.layers.targets.pop().flatten() {
                self.layers.park(t, spare_cap);
            }
        }
        self.layers.targets.resize_with(self.layers.plan.len(), || None);
        if !self.layers.plan.is_empty() || !self.layers.retained.is_empty() || !self.layers.tiled.retained.is_empty() {
            self.layers.frame_stamp += 1;
        }
        let max_dim = self.max_texture_dim.min(MAX_CACHE_DIM);
        if self.layers.plan.is_empty() {
            // No layers to plan: what closed at the last frame's end is all this frame keeps or
            // drops, exactly as dev trimmed the pool. Nothing here reads a target's size.
            self.layers.scroll_fade_blur.release_targets();
            self.layers.trim_retained(0);
        } else {
            let mut tiled_plan = self.plan_tiled_layers(isolate, max_dim, bpp);
            let reserved_targets = self.plan_over_budget_tiled_layers(&mut tiled_plan, isolate, max_dim, bpp);
            let mono_budget = self.layers.cache_budget.saturating_sub(tiled_plan.reserved_bytes);
            let mono_targets = MAX_RETAINED_TARGETS.saturating_sub(reserved_targets);
            self.layers.drop_monolithic_for_tiled(&tiled_plan.accepted, spare_cap);
            for cand in &tiled_plan.accepted {
                self.layers.plan[cand.layer_index].planned = Planned::Hidden;
            }
            // One disposition per layer, and every change to the target pools it needs, decided on
            // the pools as they are: `commit` then carries the moves out and `paint_layers` draws them.
            let layers = &mut self.layers;
            let pools = Pools { slots: &layers.targets, retained: &layers.retained, spare: &layers.spare, bpp };
            layers.planner.decide_with_target_cap(
                &layers.plan,
                &pools,
                mono_budget,
                mono_targets,
                isolate,
                max_dim,
                self.max_texture_dim,
            );
            self.commit(device);
            self.update_layer_render_reuse(instances, &staging);
            self.paint_layers(device, &staging);
            self.upload_layer_masks(device, &staging);
            self.upload_layer_motion_blurs(device, &staging);
            self.prepare_scroll_fade_blurs(device, &staging, instances);
            self.commit_tiled_layers(device, &staging, instances, tiled_plan, spare_cap);
            self.layers.drop_tiled_for_monolithic(spare_cap);
            self.layers.trim_combined_retained();
            self.rebind_stale_slab_targets(device);
            let ctx = self.descriptor_ctx(&staging);
            self.layers.slabs.flush_cached(&staging, ctx, &mut self.layers.descriptor_commit);
        }
        for t in &mut self.layers.retained {
            t.clear_page_bindings();
        }
        for rt in &mut self.layers.tiled.retained {
            rt.target.clear_page_bindings();
        }
        // A frame whose layers fell gives back what a burst grew the plan's scratch to; a frame
        // that keeps its layers, or stays empty, leaves it alone.
        if self.layers.plan.len() < before {
            let layers = &mut self.layers;
            layers.planner.settle(layers.plan.len(), layers.retained.len(), layers.spare.len());
            layers.page_bindings.settle(layers.plan.len());
            layers.tiled.shrink_scratch(layers.plan.len());
            let keep = layers.top_scopes.len().max(32);
            if layers.top_scopes.capacity() > keep * 4 { layers.top_scopes.shrink_to(keep); }
        }
        // Rebind child composites to their nearest materialized parent (opaque scopes flatten).
        let slab_gen = self.layers.slabs.generation();
        for index in 0..self.layers.plan.len() {
            if self.layers.targets[index].is_none() { continue; }
            let parent = self.layer_target(self.layers.plan[index].parent);
            let t = self.layers.targets[index].as_ref().unwrap();
            let parent_identity = parent.map(|p| self.layers.targets[p].as_ref().unwrap().identity);
            if t.composite_parent == parent_identity && (parent_identity.is_none() || t.composite_slab_gen == slab_gen) { continue; }
            let parent_proj = parent.and_then(|p| {
                self.layers.slabs.projection_binding(self.layers.targets[p].as_ref().unwrap().slab_slot.index())
            });
            let composite = slab::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &t.texture, &self.image_sampler, parent_proj);
            let t = self.layers.targets[index].as_mut().unwrap();
            t.composite = composite;
            t.composite_parent = parent_identity;
            t.composite_slab_gen = slab_gen;
        }
        if !self.layers.tiled.active.is_empty() {
            self.rebind_tiled_composites(device);
        }
        self.rebind_scroll_fade_blur_composites(device);
        let layer_fmt = self.layer_format();
        if self.layers.targets.iter().any(Option::is_some) || !self.layers.tiled.active.is_empty() || self.layers.scroll_fade_blur.has_targets() {
            self.add_layer_target_format(device, layer_fmt);
            self.add_layer_format(device, self.format);
            for index in 0..self.extra.len() { self.add_layer_format(device, self.extra[index].0); }
        }
        if self.layers.plan.iter().any(|l| l.blend == Blend::PlusLighter) && let Some(s) = &mut self.surfaces {
            s.add_plus_lighter(device, layer_fmt);
        }
        debug_assert!(self.layers.planner.dispositions.iter().zip(&self.layers.targets)
            .all(|(d, t)| t.is_some() == matches!(d, Disposition::Render { .. } | Disposition::Cached { .. })),
            "only Render and Cached layers hold a target");
        let pending_cache = self.layers.tiled.has_pending_renders() || self.layers.plan.iter().enumerate().any(|(i, _)| {
            matches!(self.layers.planner.dispositions.get(i), Some(Disposition::Render { cache: Some(_), .. }))
                && self.layers.targets.get(i).is_some_and(Option::is_some)
        });
        self.layers.cache_render_pending.store(pending_cache, std::sync::atomic::Ordering::Relaxed);
        self.layers.record_pages(instances);
        self.layers.record_hazards(instances);
        self.refresh_layer_bindings(device);
        if before > 0 || !self.layers.plan.is_empty() { self.position_layer_surfaces(queue); }
        self.layers.plan_guard = if had_unclosed || self.layers.plan.is_empty() {
            None
        } else {
            Some(self.layer_plan_guard(instances.len(), viewport))
        };
    }

    /// Carries out the moves the plan decided, in its order: the one place a target changes pool.
    fn commit(&mut self, device: &wgpu::Device) {
        for i in 0..self.layers.planner.moves.len() {
            match self.layers.planner.moves[i] {
                Move::Park(slot) => {
                    // The plan's `Drop`s trim the spares; nothing trims here.
                    if let Some(mut t) = self.layers.targets[slot].take() {
                        self.layers.slabs.reset_slot(t.slab_slot.index());
                        t.recycle();
                        self.layers.spare.push(t);
                    }
                }
                Move::DropSlot(slot) => { self.layers.targets[slot] = None; }
                Move::Swap(a, b) => self.layers.targets.swap(a, b),
                Move::Set { slot, from } => {
                    let mut t = match from {
                        Kept::Retained(at) => self.layers.retained.swap_remove(at),
                        Kept::Spare(at) => {
                            let s = self.layers.spare.swap_remove(at);
                            self.layers.slabs.reset_slot(s.slab_slot.index());
                            s
                        }
                    };
                    t.invalidate_render_reuse();
                    // A target parked before the atlas or outline texture changed binds it now,
                    // once; a spare no layer takes again never makes a bind group at all.
                    self.rebind_if_stale(device, &mut t);
                    self.layers.targets[slot] = Some(t);
                }
                Move::Create { slot, size } => self.layers.targets[slot] = Some(self.make_target(device, size)),
                Move::Unblur(slot) => {
                    if let Some(t) = self.layers.targets[slot].as_mut() {
                        if t.blur.take().is_some() { t.invalidate_render_reuse(); }
                    }
                }
                Move::Unshader(slot) => {
                    if let Some(t) = self.layers.targets[slot].as_mut() {
                        if t.shader.take().is_some() { t.invalidate_render_reuse(); }
                    }
                }
                Move::Drop(Kept::Retained(at)) => { self.layers.retained.swap_remove(at); }
                Move::Drop(Kept::Spare(at)) => { self.layers.spare.swap_remove(at); }
            }
            #[cfg(any(test, feature = "test-hooks"))]
            self.layers.watch_peak();
        }
    }

    /// A target of `size`, backed by a slot in the shared projection and quad buffer slabs.
    fn make_target(&mut self, device: &wgpu::Device, size: [u32; 2]) -> Target {
        let (width, height) = (size[0], size[1]);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("isolated group"), size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: self.layer_format(), usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let slab_slot = self.layers.slabs.alloc_slot(device);
        let slab_gen = self.layers.slabs.generation();
        let proj_binding = self.layers.slabs.projection_binding(slab_slot.index());
        let base = slab::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &self.atlas, &self.image_sampler, proj_binding);
        let composite = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &texture, &self.image_sampler, None);
        self.layers.allocations += 1;
        Target { texture, view, slab_slot, slab_gen,
            identity: self.layers.allocations, composite_parent: None, composite_slab_gen: slab_gen,
            base, composite, images: Vec::new(), glyphs: Vec::new(),
            bound_images: Vec::new(), bound_glyphs: Vec::new(), needed_images: Vec::new(), needed_glyphs: Vec::new(), cached_images: Vec::new(),
            blur: None, shader: None,
            cache: None, last_used: 0, content_size: [0.0; 2], binding: self.layers.bindings,
            rendered_sig: None, rendered_image_mask: 0, encoded_lost_gen: 0, encoded_error_gen: 0,
            encoded: std::sync::atomic::AtomicBool::new(false),
            encoded_submit_gen: std::sync::atomic::AtomicU64::new(0),
            encoded_drop_gen: std::sync::atomic::AtomicU64::new(0), skip_render: false,
            #[cfg(any(test, feature = "test-hooks"))]
            outline_rows: self.uber.outlines().map_or(0, wgpu::Texture::height) }
    }

    /// Draws what each layer's disposition says: its target's descriptor, its blur, and the quad
    /// that composites it.
    fn paint_layers(&mut self, device: &wgpu::Device, staging: &rune_staging::Staging) {
        let stamp = self.layers.frame_stamp;
        let ctx = self.descriptor_ctx(staging);
        for index in 0..self.layers.plan.len() {
            let l = self.layers.plan[index];
            match self.layers.planner.dispositions[index] {
                Disposition::Skip | Disposition::Inline | Disposition::Tiled { .. } | Disposition::ScrollFadeBlur { .. } => {}
                Disposition::Cached { rect, cache } => {
                    let t = self.layers.targets[index].as_mut().expect("a claimed cache has its target");
                    t.cache = cache;
                    if cache.is_some() { t.last_used = stamp; }
                    self.write_layer_quad(index, rect, true, ctx);
                }
                Disposition::Render { rect, cache } => {
                    let t = self.layers.targets[index].as_mut().expect("a rendering layer has its target");
                    t.cache = cache;
                    t.last_used = stamp;
                    t.content_size = [rect[2], rect[3]];
                    let slot = t.slab_slot.index();
                    let skip_render = t.skip_render;
                    // A scratch the layer no longer wants was dropped by `Move::Unshader` /
                    // `Move::Unblur`, before any later layer's texture existed.
                    if let Some(shader_idx) = l.shader {
                        let cache = self.layers.element_shaders.as_ref().expect("prepared element shader cache");
                        if t.shader.is_none() {
                            t.shader = Some(cache.scratch(device, t.texture.size()));
                            self.layers.allocations += 1;
                        }
                        let draw = &self.layers.pending_shaders[shader_idx];
                        t.shader.as_mut().unwrap().prepare(staging, draw, draw.spec.content_hash(), rect, self.srgb_blend);
                    }
                    if !skip_render {
                        if l.blur > 0.0 {
                            let pipeline = self.layers.blur.as_ref().expect("prepared layer blur");
                            if t.blur.is_none() {
                                t.blur = Some(pipeline.scratch(device, &t.texture, [rect[2], rect[3]], l.blur));
                                self.layers.allocations += 1;
                            }
                            self.layers.allocations += u64::from(t.blur.as_mut().unwrap().prepare(
                                device, pipeline, staging, [rect[2], rect[3]], l.blur, l.blend == Blend::PlusLighter,
                            ));
                        }
                        self.layers.slabs.write_projection_cached(slot, rect, ctx, &mut self.layers.descriptor_commit);
                    }
                    self.write_layer_quad(index, rect, false, ctx);
                }
            }
            #[cfg(any(test, feature = "test-hooks"))]
            self.layers.watch_peak();
        }
    }

    /// Pre-checks the lazy layer pipelines (`Isolation`, `PlusLighter`, `LayerBlur`) that
    /// `instances` require without acquiring a canvas texture or encoding a GPU frame.
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    pub fn precheck_layer_features(&mut self, device: &wgpu::Device, instances: &[Instance]) {
        let (isolation, plus_lighter, blur) = needed_layer_features(instances);
        if !isolation && !plus_lighter && !blur && !self.breakers.checking() { return; }
        self.check_features(device, |feature| match feature {
            breaker::Feature::Isolation => isolation,
            breaker::Feature::PlusLighter => plus_lighter,
            breaker::Feature::LayerBlur => blur,
        });
    }

    /// Builds and checks the pipelines this frame's layers need (`breaker`), and plans the frame
    /// without the ones the device refused or hasn't taken yet: a dissolve as source-over, a blur
    /// unblurred. Whether layers can isolate; when they can't, each group draws in its parent.
    fn check_layer_features(&mut self, device: &wgpu::Device) -> bool {
        // Validate/compile any custom element shaders first; invalid or pending shaders clear
        // `l.shader` so the layer falls back to drawing unshaded cleanly.
        let has_shaders = self.layers.plan.iter().any(|l| l.planned != Planned::Hidden && l.shader.is_some());
        if has_shaders {
            #[cfg(target_arch = "wasm32")]
            let wake = self.uber_check_wake.clone();
            let layer_fmt = self.layer_format();
            #[cfg(not(target_arch = "wasm32"))]
            let sync_compile = self.layers.sync_element_shaders;
            let cache = self.layers.element_shaders.get_or_insert_with(|| element_shader::Cache::new(device, layer_fmt));
            for l in &mut self.layers.plan {
                if l.planned == Planned::Hidden { continue; }
                let Some(idx) = l.shader else { continue };
                let spec = &self.layers.pending_shaders[idx].spec;
                #[cfg(target_arch = "wasm32")]
                let ready = cache.prepare_pipeline(device, spec, &wake).is_some();
                #[cfg(not(target_arch = "wasm32"))]
                let ready = match (&self.frame_wake, sync_compile) {
                    (Some(wake), false) => {
                        cache.prepare_pipeline_async(device, spec, &mut self.element_shader_worker, wake).is_some()
                    }
                    _ => cache.prepare_pipeline_sync_with_worker(device, spec, &mut self.element_shader_worker).is_some(),
                };
                if !ready {
                    l.shader = None;
                }
            }
        } else if let Some(cache) = &mut self.layers.element_shaders {
            #[cfg(target_arch = "wasm32")]
            let _ = cache.poll_checks();
            #[cfg(not(target_arch = "wasm32"))]
            let _ = cache.poll_worker(&mut self.element_shader_worker);
        }
        // A layer a cache covers counts: the cache can still miss and draw it this frame.
        let shown = || self.layers.plan.iter().enumerate().filter(|(_, l)| l.planned != Planned::Hidden);
        let isolation = shown().any(|(index, _)| self.isolates(index));
        let plus_lighter = shown().any(|(_, l)| l.blend == Blend::PlusLighter);
        let blur = shown().any(|(_, l)| l.blur > 0.0);
        if !isolation && !plus_lighter && !blur && !self.breakers.checking() { return false; }
        self.check_features(device, |feature| match feature {
            breaker::Feature::Isolation => isolation,
            breaker::Feature::PlusLighter => plus_lighter,
            breaker::Feature::LayerBlur => blur,
        });
        let working = |feature| self.breakers.health(feature).working();
        let (isolate, add, blur) = (working(breaker::Feature::Isolation), working(breaker::Feature::PlusLighter), working(breaker::Feature::LayerBlur));
        for l in &mut self.layers.plan {
            if !add { l.blend = Blend::SourceOver; }
            if !blur { l.blur = 0.0; }
            if !isolate { l.shader = None; l.mask = None; l.motion_blur = None; l.motion_blur_reach = [0.0; 2]; l.scroll_fade_blur = None; l.blend_mode = BlendMode::Normal; }
        }
        if isolate { self.ensure_blend_mode_pipelines(device); self.ensure_affine_layer_pipelines(device, add && plus_lighter); self.ensure_mask_layer_pipelines(device, add && plus_lighter); self.ensure_motion_blur_layer_pipelines(device, add && plus_lighter); self.ensure_scroll_fade_blur_pipelines(device, add && plus_lighter); }
        isolate
    }

    /// Whether layer `index` needs a target of its own to draw as asked, while planning.
    pub fn isolates(&self, index: usize) -> bool {
        let l = &self.layers.plan[index];
        let additive_parent = l.parent.is_some_and(|p| self.layers.plan[p].blend == Blend::PlusLighter);
        !l.blend_mode.is_normal() || spec_isolates(l.cache.is_some(), l.shader.is_some() || l.mask.is_some() || l.motion_blur.is_some() || l.scroll_fade_blur.is_some(), l.opacity, l.blend, additive_parent, l.blur, l.fade, l.clip, l.turn.is_some(), l.hole)
    }

    pub fn add_layer_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.layers.pipelines.iter().any(|(f, _)| *f == format) { return; }
        // With the standard `"vs"` vertex entry, the layer composite pipeline for `format` is
        // identical to the renderer's own main or `extra` uber pipeline; clone instead of
        // compiling a duplicate.
        let pipeline = if self.vertex_entry == "vs" {
            if format == self.format {
                Some(self.pipeline.clone())
            } else {
                self.extra.iter().find(|(f, _)| *f == format).map(|(_, p)| p.clone())
            }
        } else {
            None
        };
        let pipeline = pipeline.unwrap_or_else(|| {
            self.cached_uber_pipeline(device, format, "vs", Blend::SourceOver)
        });
        self.layers.pipelines.push((format, pipeline));
        if let Some(a) = &mut self.layers.affine { a.ensure_for_format(device, format); }
        if let Some(m) = &mut self.layers.mask { m.ensure_for_format(device, format); }
        if let Some(mb) = &mut self.layers.motion_blur { mb.ensure_for_format(device, format); }
        if let Some(sfb) = &mut self.layers.scroll_fade_blur.pipelines { sfb.ensure_for_format(device, format); }
        self.ensure_blend_modes_for_format(device, format);
    }

    fn layer_target(&self, mut layer: Option<usize>) -> Option<usize> {
        while let Some(index) = layer {
            if self.layers.targets[index].is_some() { return Some(index); }
            layer = self.layers.plan[index].parent;
        }
        None
    }

    pub fn layer_blend(&self, target: Option<usize>) -> Blend {
        target.map_or(Blend::SourceOver, |p| self.layers.plan[p].blend)
    }

    pub fn position_layer_surfaces(&self, queue: &wgpu::Queue) {
        let Some(s) = &self.surfaces else { return };
        for index in 0..s.len() {
            let before = s.before_instance(index);
            let layer = self.layers.plan.iter().rposition(|l| before > l.begin && before <= l.end);
            let bounds = self.layer_target(layer).map_or(
                [0.0, 0.0, self.layers.viewport.0 as f32, self.layers.viewport.1 as f32],
                |p| self.layers.planner.dispositions.get(p).map_or([0.0; 4], |d| d.rect()));
            // prepare_surfaces may precede prepare on the first frame.
            if bounds[2] > 0.0 && bounds[3] > 0.0 { s.target(queue, index, bounds); }
        }
    }
}
