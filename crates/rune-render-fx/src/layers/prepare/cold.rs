//! Outlined cold layer-prepare paths: empty-plan teardown, tiled/over-budget planning and trim,
//! custom fade-stop globals, composite rebinding, and element-shader/feature health checks.

use super::super::fx_ext::{LayersTilesGpuFxExt as _, LayersTilesOverBudgetFxExt as _};
use super::super::*;

#[cold] #[inline(never)]
pub(super) fn release_empty_plan_targets(renderer: &mut crate::Renderer, cache_budget: u64) {
    // No layers to plan: what closed at the last frame's end is all this frame keeps or
    // drops, exactly as dev trimmed the pool. Nothing here reads a target's size.
    use crate::backdrop_blur::BackdropBlurFxExt as _;
    let any_oversized = renderer.layers.fx.layers_ref().is_some_and(|fx| {
        fx.drop_shadow.has_oversized_uniforms()
            || fx.mask.as_ref().is_some_and(mask::MaskPipelines::is_oversized)
            || fx.cutout.as_ref().is_some_and(cutout::InlineCutoutPipelines::is_oversized)
            || fx.motion_blur.as_ref().is_some_and(motion_blur::MotionBlurPipelines::is_oversized)
    }) || renderer.backdrop_blur.blur_ref().is_some_and(|b| b.is_idle() && b.has_oversized_uniforms());
    if any_oversized {
        renderer.layers.encode_tracker.prune_finished();
    }
    let in_flight = any_oversized
        && (renderer.uploads.unsubmitted_flush.load(std::sync::atomic::Ordering::Acquire)
            || renderer.uploads.outstanding_encoders.load(std::sync::atomic::Ordering::Acquire) > 0);
    let device = if any_oversized && !in_flight { renderer.live_device_for_trim() } else { None };
    let fx = renderer.layers.fx.layers_mut().unwrap();
    fx.scroll_fade_blur.release_targets();
    if any_oversized {
        fx.drop_shadow.release_targets_and_shrink(device.as_ref(), in_flight);
        if let Some(m) = fx.mask.as_mut() {
            match device.as_ref() { Some(dev) => m.shrink_to_initial(dev), None => m.mark_shrink_pending() }
        }
        if fx.inline_cutouts.is_empty() && let Some(c) = fx.cutout.as_mut() {
            match device.as_ref() { Some(dev) => c.shrink_to_initial(dev), None => c.mark_shrink_pending() }
        }
        if let Some(mb) = fx.motion_blur.as_mut() && let Some(dev) = device.as_ref() {
            mb.shrink_to_initial(dev);
        }
    } else {
        fx.drop_shadow.release_targets();
    }
    fx.blur_atlas.release_targets();
    if let Some(re) = fx.render_effect.as_mut() {
        re.release();
    }
    fx.release_blur_pool();
    fx.trim_retained(0, cache_budget);
    if let Some(dev) = device.as_ref()
        && let Some(blur) = renderer.backdrop_blur.blur_mut()
        && blur.is_idle()
        && !blur.prev_unsubmitted_flush
    {
        blur.shrink_to_initial(dev);
    }
}

#[inline(never)]
pub(super) fn plan_tiled_and_over_budget(
    renderer: &mut crate::Renderer, isolate: bool, max_dim: u32, bpp: u64, spare_cap: u64, max_targets: usize,
) -> (tiles::TiledFramePlan, usize) {
    let mut tiled_plan = renderer.plan_tiled_layers(isolate, max_dim, bpp);
    let reserved_targets = renderer.plan_over_budget_tiled_layers(&mut tiled_plan, isolate, max_dim, bpp);
    {
        let fx = renderer.layers.fx.layers_mut().unwrap();
        fx.drop_monolithic_for_tiled(&tiled_plan.accepted, spare_cap, max_targets);
        for cand in &tiled_plan.accepted {
            fx.plan[cand.layer_index].planned = Planned::Hidden;
        }
    }
    (tiled_plan, reserved_targets)
}

/// Allocates or updates per-layer `Globals` buffers for `ScrollFade::stops` overrides before
/// `prepare_scroll_fade_blurs` so strip child composites bind them on Frame 0.
#[cold] #[inline(never)]
pub(super) fn sync_fade_stop_globals(renderer: &mut crate::Renderer, device: &rune_gpu::Device, staging: &rune_staging::Staging) {
    let byte_source = renderer.uploads.srgb.is_some_and(|(_, bs, _)| bs);
    #[cfg(any(test, feature = "test-hooks"))]
    let plain_enabled = !renderer.uploads.disable_plain_image_view
        && crate::pipelines::descriptors::supports_plain_image_view(device);
    #[cfg(not(any(test, feature = "test-hooks")))]
    let plain_enabled = crate::pipelines::descriptors::supports_plain_image_view(device);
    let dither_mask = renderer.dither_mask();
    let fx = renderer.layers.fx.layers_mut().unwrap();
    for index in 0..fx.plan.len() {
        let Some(stops) = fx.plan[index].fade_stops else { continue };
        let Some(t) = fx.targets[index].as_mut() else { continue };
        let globals = Globals {
            viewport: [renderer.layers.viewport.0 as f32, renderer.layers.viewport.1 as f32],
            pad: [plain_enabled as u8 as f32, dither_mask as f32],
            flags: [renderer.srgb_blend as u8 as f32, byte_source as u8 as f32, stops[0], stops[1]],
        };
        let words: [u32; 8] = bytemuck::cast(globals);
        match &mut t.composite_globals {
            Some((buf, cached)) => {
                if *cached != words {
                    staging.write_buffer(buf, 0, bytemuck::bytes_of(&globals));
                    *cached = words;
                }
            }
            None => {
                let buf = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
                    label: Some("layer fade globals"), size: std::mem::size_of::<Globals>() as u64,
                    usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST, mapped_at_creation: false,
                }));
                staging.write_buffer(&buf, 0, bytemuck::bytes_of(&globals));
                t.composite_globals = Some((buf, words));
                t.composite_globals_state = CompositeGlobalsState::Stale;
            }
        }
    }
}

#[inline(never)]
pub(super) fn finish_tiled_and_trim(
    renderer: &mut crate::Renderer, device: &rune_gpu::Device, staging: &rune_staging::Staging,
    instances: &[Instance], tiled_plan: tiles::TiledFramePlan, spare_cap: u64, max_targets: usize,
) {
    renderer.commit_tiled_layers(device, staging, instances, tiled_plan, spare_cap);
    encode::opaque::refresh_tiled_opaque_rects(renderer, instances);
    {
        let fx = renderer.layers.fx.layers_mut().unwrap();
        fx.drop_tiled_for_monolithic(spare_cap, max_targets);
        fx.trim_combined_retained(renderer.layers.cache_budget);
        if renderer.layers.spare_policy != SparePolicy::STANDARD {
            fx.trim_spare(spare_cap, max_targets);
            let _compacted = fx.compact_spare_slots();
        }
    }
    if renderer.layers.fx.layers_ref().is_some_and(|fx| {
        fx.inline_cutouts.is_empty()
            && fx.cutout.as_ref().is_some_and(cutout::InlineCutoutPipelines::is_oversized)
    }) {
        let can_shrink = renderer.uploads.outstanding_encoders.load(std::sync::atomic::Ordering::Acquire) == 0
            && !renderer.uploads.unsubmitted_flush.load(std::sync::atomic::Ordering::Acquire)
            && !renderer.host_hooks.as_ref().is_some_and(|h| h.is_lost());
        if let Some(fx) = renderer.layers.fx.layers_mut() && let Some(c) = fx.cutout.as_mut() {
            if can_shrink { c.shrink_to_initial(device); } else { c.mark_shrink_pending(); }
        }
    }
}

/// Rebinds child composites to their nearest materialized parent (opaque scopes flatten), and
/// switches between frame-wide and per-layer `Globals` buffers for `ScrollFade::stops`.
#[inline(never)]
pub(super) fn rebind_layer_composites(renderer: &mut crate::Renderer, device: &rune_gpu::Device, slab_gen: u64, plan_len: usize) {
    for index in 0..plan_len {
        let Some((l_stops, parent)) = renderer.layers.fx.layers_ref().and_then(|fx| {
            fx.targets[index].as_ref()?;
            let l = &fx.plan[index];
            Some((l.fade_stops, l.parent))
        }) else {
            continue;
        };
        let parent_key = renderer.layer_parent_key(parent);
        let want_state = if l_stops.is_some() { CompositeGlobalsState::Custom } else { CompositeGlobalsState::Main };
        let fx = renderer.layers.fx.layers_mut().unwrap();
        let t = fx.targets[index].as_ref().unwrap();
        if t.composite_parent == parent_key && (parent_key.is_none() || t.composite_slab_gen == slab_gen) && t.composite_globals_state == want_state {
            continue;
        }
        let parent_proj = parent_key
            .and_then(|(_, slot)| fx.slabs.projection_binding(slot))
            .or_else(|| l_stops.map(|_| (&*renderer.globals, renderer.globals.size() - slab::PROJ_BYTES)));
        let globals_buf = if l_stops.is_some() { t.composite_globals.as_ref().map_or(&renderer.globals, |(b, _)| b) } else { &renderer.globals };
        let (composite, composite_mip0) = super::super::filter::composite_bind_groups(device, &renderer.bind_layout, globals_buf, &renderer.spatial_buf, renderer.uber.outlines(), &renderer.atlas, &t.texture, &renderer.image_sampler, fx.mip_sampler.as_ref(), parent_proj);
        let t = fx.targets[index].as_mut().unwrap();
        t.composite = composite;
        t.composite_mip0 = composite_mip0;
        t.composite_parent = parent_key;
        t.composite_slab_gen = slab_gen;
        t.composite_globals_state = want_state;
        if l_stops.is_none() { t.composite_globals = None; }
    }
}

#[cold] #[inline(never)]
pub(super) fn prepare_layer_shader(
    renderer: &mut crate::Renderer, device: &rune_gpu::Device, staging: &rune_staging::Staging,
    index: usize, shader_idx: usize, rect: [f32; 4],
) {
    let has_blur = renderer
        .layers
        .fx
        .layers_ref()
        .and_then(|fx| fx.targets.get(index)?.as_ref())
        .is_some_and(|t| t.blur.is_some());
    let stand_in = (!has_blur && encode::shader_in_place::shader_needs_no_target(renderer, index))
        || encode::shader_in_place::shader_reads_no_input(renderer, index);
    let fx = renderer.layers.fx.layers_mut().expect("active layers FX state");
    let t = fx.targets[index].as_mut().expect("a rendering layer has its target");
    let cache = renderer.layers.element_shaders.as_ref().expect("prepared element shader cache");
    let tex_size = if stand_in {
        rune_gpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }
    } else {
        t.texture.size()
    };
    if t.shader.as_ref().is_some_and(|s| s.texture.width() < tex_size.width || s.texture.height() < tex_size.height) {
        t.shader = None;
    }
    if t.shader.is_none() {
        t.shader = Some(cache.scratch(device, tex_size));
        fx.allocations += 1;
        crate::build_obs::emit_layer_target_allocated([tex_size.width, tex_size.height], t.texture.format(), false);
    }
    let draw = &renderer.layers.pending_shaders[shader_idx];
    t.shader.as_mut().unwrap().prepare(
        device, cache, staging, draw, shader_idx, draw.spec.content_hash(),
        rect, renderer.srgb_blend, &renderer.images, &renderer.layers.page_bindings,
    );
}

#[cold] #[inline(never)]
pub(super) fn check_layer_shaders(renderer: &mut crate::Renderer, device: &rune_gpu::Device) {
    let has_shaders = renderer
        .layers
        .fx
        .layers_ref()
        .is_some_and(|fx| fx.plan.iter().any(|l| l.planned != Planned::Hidden && l.shader.is_some()));
    if has_shaders {
        #[cfg(target_arch = "wasm32")]
        let wake = renderer.uber_check_wake.clone();
        let layer_fmt = renderer.layer_format();
        #[cfg(not(target_arch = "wasm32"))]
        let sync_compile = renderer.layers.sync_element_shaders;
        let cache = renderer.layers.element_shaders.get_or_insert_with(|| element_shader::Cache::new(device, layer_fmt));
        let fx = renderer.layers.fx.layers_mut().unwrap();
        for i in 0..fx.plan.len() {
            if fx.plan[i].planned == Planned::Hidden { continue; }
            if fx.plan[i].parent.is_some_and(|p| fx.plan[p].planned == Planned::Hidden) {
                fx.plan[i].planned = Planned::Hidden;
                fx.plan[i].shader = None;
                continue;
            }
            let Some(idx) = fx.plan[i].shader else { continue };
            let draw = &renderer.layers.pending_shaders[idx];
            let spec = &draw.spec;
            let pending = draw.pending;
            #[cfg(target_arch = "wasm32")]
            let status = cache.prepare_pipeline_status(device, spec, &wake);
            #[cfg(not(target_arch = "wasm32"))]
            let status = match (&renderer.frame_wake, sync_compile) {
                (Some(wake), false) => {
                    cache.prepare_pipeline_async(device, spec, &mut renderer.element_shader_worker, wake)
                }
                _ => cache.prepare_pipeline_sync_with_worker(device, spec, &mut renderer.element_shader_worker),
            };
            match status {
                element_shader::PipelineStatus::Ready(_) => {}
                element_shader::PipelineStatus::Pending => {
                    fx.plan[i].shader = None;
                    if pending == element_shader::ShaderPending::Hidden {
                        fx.plan[i].planned = Planned::Hidden;
                    }
                }
                element_shader::PipelineStatus::Broken => fx.plan[i].shader = None,
            }
        }
    } else if let Some(cache) = &mut renderer.layers.element_shaders {
        #[cfg(target_arch = "wasm32")]
        let _polled = cache.poll_checks();
        #[cfg(not(target_arch = "wasm32"))]
        let _polled = cache.poll_worker(&mut renderer.element_shader_worker);
    }
}

#[cold] #[inline(never)]
fn degrade_unsupported_layers(renderer: &mut crate::Renderer, isolate: bool, add: bool, blur: bool, isolation_checking: bool) -> bool {
    let mut shader_waiting_isolation = false;
    if let Some(fx) = renderer.layers.fx.layers_mut() {
    for i in 0..fx.plan.len() {
        if !add { fx.plan[i].blend = Blend::SourceOver; }
        if !blur { fx.plan[i].blur = 0.0; }
        if !isolate {
            if fx.plan[i].planned != Planned::Hidden {
                let parent_hidden = fx.plan[i].parent.is_some_and(|p| fx.plan[p].planned == Planned::Hidden);
                let ready_shader = if isolation_checking { fx.plan[i].shader } else { None };
                if ready_shader.is_some() {
                    shader_waiting_isolation = true;
                }
                let hide_pending = ready_shader.is_some_and(|idx| {
                    renderer.layers.pending_shaders[idx].pending == element_shader::ShaderPending::Hidden
                });
                if parent_hidden || hide_pending {
                    fx.plan[i].planned = Planned::Hidden;
                }
            }
            let l = &mut fx.plan[i];
            l.shader = None; l.mask = None; l.motion_blur = None; l.motion_blur_reach = [0.0; 2]; l.scroll_fade_blur = None; l.drop_shadow = None; l.drop_shadow_reach = [0.0; 4]; l.render_effect = None; l.render_effect_reach = [0.0; 4]; l.blend_mode = BlendMode::Normal; l.isolated = false; l.filter = LayerFilter::Linear; l.mips = false;
        }
    }
    }
    shader_waiting_isolation
}

/// Builds and checks the pipelines this frame's layers need (`breaker`), and plans the frame
/// without the ones the device refused or hasn't taken yet: a dissolve as source-over, a blur
/// unblurred. Whether layers can isolate; when they can't, each group draws in its parent.
#[inline(never)]
pub(super) fn check_layer_features(renderer: &mut crate::Renderer, device: &rune_gpu::Device) -> (bool, bool) {
    // Validate/compile any custom element shaders first: broken shaders fall back unshaded,
    // while pending shaders either fall back unshaded (default) or hide the layer until ready.
    if let Some(sh) = element_shader::hooks::get() {
        (sh.check_layer_shaders)(renderer, device);
    } else if let Some(fx) = renderer.layers.fx.layers_mut() {
        debug_assert!(
            !fx.plan.iter().any(|l| l.planned != Planned::Hidden && l.shader.is_some()),
            "ElementShader layer prepared without ELEMENT_SHADER_RENDER_HOOK registered"
        );
        for l in &mut fx.plan {
            l.shader = None;
        }
    }
    // A layer a cache covers counts: the cache can still miss and draw it this frame.
    let fx_plan = renderer.layers.fx.layers_ref().map_or(&[][..], |fx| fx.plan.as_slice());
    let shown = || fx_plan.iter().enumerate().filter(|(_, l)| l.planned != Planned::Hidden);
    let has_cohort = !renderer.layers.blur_cohort.is_empty();
    let isolation = shown().any(|(index, _)| renderer.isolates(index)) || has_cohort;
    let plus_lighter = shown().any(|(_, l)| l.blend == Blend::PlusLighter);
    let blur_wanted = shown().any(|(_, l)| l.blur > 0.0) || has_cohort;
    let blur = blur_wanted && super::super::hooks::shader_effects().is_some();
    debug_assert!(!blur_wanted || blur, "blur layer prepared without LAYER_SHADER_EFFECTS_HOOK registered");
    if !isolation && !plus_lighter && !blur && !renderer.breakers.checking() { return (false, false); }
    renderer.check_features_inner(device, |feature| match feature {
        breaker::Feature::Isolation => isolation,
        breaker::Feature::PlusLighter => plus_lighter,
        breaker::Feature::LayerBlur => blur,
    });
    let working = |feature| renderer.breakers.health(feature).working();
    let (isolate, add, blur) = (working(breaker::Feature::Isolation), working(breaker::Feature::PlusLighter), working(breaker::Feature::LayerBlur));
    let shader_waiting_isolation = if !add || !blur || !isolate {
        let isolation_checking = matches!(renderer.breakers.health(breaker::Feature::Isolation), breaker::Health::Checking { .. });
        degrade_unsupported_layers(renderer, isolate, add, blur, isolation_checking)
    } else { false };
    if isolate {
        renderer.ensure_blend_mode_pipelines(device);
        super::super::hooks::ensure_shader_layer_pipelines(renderer, device, add && plus_lighter);
    }
    (isolate, shader_waiting_isolation)
}
