use super::*;

/// Whether `maybe_drop_startup_shader_modules` may fall back to the caller-supplied `device` to
/// drain Windows DX12's `shader_cache` after `drop_shader_modules()` ran.
///
/// Only standalone renderers (`!has_host_hooks`) whose `uploads.device` has not yet been
/// populated may use this fallback. When a host is attached, `drop_shader_modules()` already
/// queried its weak device lease via `live_device_for_trim()`; a refused lease must never bypass
/// the host guard and touch a potentially removed DX12 device.
#[cfg(all(not(target_arch = "wasm32"), any(target_os = "windows", test)))]
pub(super) const fn should_fallback_clear_dx12_shader_cache(
    has_host_hooks: bool,
    has_cached_upload_device: bool,
) -> bool {
    !has_host_hooks && !has_cached_upload_device
}

#[cfg(not(target_arch = "wasm32"))]
fn checked_build<T>(device: &wgpu::Device, build: impl FnOnce() -> T) -> Result<T, String> {
    let (value, errors) = rune_gpu::health::with_error_scopes(device, build);
    match errors.internal.or(errors.memory).or(errors.validation) {
        None => Ok(value),
        Some(err) => Err(err.to_string()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
fn build_isolation(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &mut Option<dxbc::Shaders>,
    uber_key: crate::pipelines::cache::UberKey,
    format: wgpu::TextureFormat,
    layer_format: wgpu::TextureFormat,
    vertex_entry: &'static str,
    #[cfg(any(test, feature = "test-hooks"))] refuse: Option<breaker::Feature>,
) -> Result<WarmedIsolation, String> {
    use crate::pipelines::cache;
    #[cfg(any(test, feature = "test-hooks"))]
    let refused = refuse == Some(breaker::Feature::Isolation);
    #[cfg(not(any(test, feature = "test-hooks")))]
    let refused = false;
    let target_format = if refused { wgpu::TextureFormat::Rgba8Snorm } else { layer_format };
    let device_cache = (!refused).then(|| cache::for_device(device)).flatten();
    let target_key = cache::UberPipelineKey { uber: uber_key, format: target_format, vertex_entry, blend: Blend::SourceOver };
    let mut local_shader = shader.clone();
    let mut any_rebuilt = false;
    let built = checked_build(device, || {
        let mut build = |fmt, entry| {
            let (p, rebuilt) = Renderer::build_uber_pipeline_lazy(device, uber_key, layout, &mut local_shader, fmt, entry, Blend::SourceOver);
            any_rebuilt |= rebuilt;
            p
        };
        let target = device_cache
            .as_ref()
            .and_then(|c| c.get_uber_pipeline(target_key))
            .unwrap_or_else(|| build(target_format, vertex_entry));
        let composites = if vertex_entry == "vs" {
            Vec::new()
        } else {
            let main_key = cache::UberPipelineKey { uber: uber_key, format, vertex_entry: "vs", blend: Blend::SourceOver };
            let main_comp = device_cache
                .as_ref()
                .and_then(|c| c.get_uber_pipeline(main_key))
                .unwrap_or_else(|| build(format, "vs"));
            // Exact capacity for the main and (when distinct) layer composite: no regrow on push.
            let mut list = Vec::with_capacity(1 + usize::from(format != layer_format));
            list.push((format, main_comp));
            if format != layer_format {
                let layer_key = cache::UberPipelineKey { uber: uber_key, format: target_format, vertex_entry: "vs", blend: Blend::SourceOver };
                let layer_comp = device_cache
                    .as_ref()
                    .and_then(|c| c.get_uber_pipeline(layer_key))
                    .unwrap_or_else(|| build(target_format, "vs"));
                list.push((layer_format, layer_comp));
            }
            list
        };
        WarmedIsolation { target, composites }
    })?;
    if let Some(s) = local_shader {
        if any_rebuilt && let Some(c) = &device_cache {
            c.set_uber_shader(uber_key, s.clone());
        }
        if shader.is_none() {
            *shader = Some(s);
        }
    }
    if let Some(c) = &device_cache {
        c.put_uber_pipeline(target_key, built.target.clone());
        for (fmt, pipe) in &built.composites {
            c.put_uber_pipeline(
                cache::UberPipelineKey { uber: uber_key, format: *fmt, vertex_entry: "vs", blend: Blend::SourceOver },
                pipe.clone(),
            );
        }
    }
    Ok(built)
}

#[cfg(not(target_arch = "wasm32"))]
fn build_affine(device: &wgpu::Device, bind_layout: &wgpu::BindGroupLayout, uber_key: crate::pipelines::cache::UberKey, format: wgpu::TextureFormat, layer_format: wgpu::TextureFormat, cancelled: &dyn Fn() -> bool) -> Option<layers::affine::AffinePipelines> {
    let affine = checked_build(device, || {
        let mut a = layers::affine::AffinePipelines::new(device, bind_layout, uber_key);
        a.ensure(device, format, BlendMode::Normal);
        if layer_format != format && !cancelled() { a.ensure(device, layer_format, BlendMode::Normal); }
        a.drop_shader_module();
        a
    }).ok();
    if affine.is_some() { crate::pipelines::cache::flush_pipeline_cache_async(device); }
    affine
}

#[cfg(not(target_arch = "wasm32"))]
fn build_mask(device: &wgpu::Device, bind_layout: &wgpu::BindGroupLayout, uber_key: crate::pipelines::cache::UberKey, format: wgpu::TextureFormat, layer_format: wgpu::TextureFormat, cancelled: &dyn Fn() -> bool) -> Option<layers::mask::MaskPipelines> {
    let mask = checked_build(device, || {
        let mut m = layers::mask::MaskPipelines::new(device, bind_layout, uber_key);
        m.ensure(device, format, BlendMode::Normal);
        if layer_format != format && !cancelled() { m.ensure(device, layer_format, BlendMode::Normal); }
        m.drop_shader_module();
        m
    }).ok();
    if mask.is_some() { crate::pipelines::cache::flush_pipeline_cache_async(device); }
    mask
}

#[cfg(not(target_arch = "wasm32"))]
fn build_plus_lighter(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &mut Option<dxbc::Shaders>,
    uber_key: crate::pipelines::cache::UberKey,
    layer_format: wgpu::TextureFormat,
    vertex_entry: &'static str,
    #[cfg(any(test, feature = "test-hooks"))] refuse: Option<breaker::Feature>,
) -> Result<(wgpu::RenderPipeline, wgpu::RenderPipeline), String> {
    use crate::pipelines::cache;
    #[cfg(any(test, feature = "test-hooks"))]
    let refused = refuse == Some(breaker::Feature::PlusLighter);
    #[cfg(not(any(test, feature = "test-hooks")))]
    let refused = false;
    let target_format = if refused { wgpu::TextureFormat::Rgba8Snorm } else { layer_format };
    let device_cache = (!refused).then(|| cache::for_device(device)).flatten();
    let primary_key = cache::UberPipelineKey { uber: uber_key, format: target_format, vertex_entry, blend: Blend::PlusLighter };
    let comp_key = cache::UberPipelineKey { uber: uber_key, format: target_format, vertex_entry: "vs", blend: Blend::PlusLighter };
    let mut local_shader = shader.clone();
    let mut any_rebuilt = false;
    let (primary, composite) = checked_build(device, || {
        let mut build = |entry| {
            let (p, rebuilt) = Renderer::build_uber_pipeline_lazy(device, uber_key, layout, &mut local_shader, target_format, entry, Blend::PlusLighter);
            any_rebuilt |= rebuilt;
            p
        };
        let primary = device_cache
            .as_ref()
            .and_then(|c| c.get_uber_pipeline(primary_key))
            .unwrap_or_else(|| build(vertex_entry));
        let composite = if vertex_entry == "vs" {
            primary.clone()
        } else {
            device_cache
                .as_ref()
                .and_then(|c| c.get_uber_pipeline(comp_key))
                .unwrap_or_else(|| build("vs"))
        };
        (primary, composite)
    })?;
    if let Some(s) = local_shader {
        if any_rebuilt && let Some(c) = &device_cache {
            c.set_uber_shader(uber_key, s.clone());
        }
        if shader.is_none() {
            *shader = Some(s);
        }
    }
    if let Some(c) = &device_cache {
        c.put_uber_pipeline(primary_key, primary.clone());
        if vertex_entry != "vs" {
            c.put_uber_pipeline(comp_key, composite.clone());
        }
    }
    Ok((primary, composite))
}

#[cfg(not(target_arch = "wasm32"))]
fn build_layer_blur(
    device: &wgpu::Device,
    layer_format: wgpu::TextureFormat,
    #[cfg(any(test, feature = "test-hooks"))] refuse: Option<breaker::Feature>,
) -> Result<layer_blur::Pipeline, String> {
    use crate::pipelines::cache;
    #[cfg(any(test, feature = "test-hooks"))]
    let refused = refuse == Some(breaker::Feature::LayerBlur);
    #[cfg(not(any(test, feature = "test-hooks")))]
    let refused = false;
    let target_format = if refused { wgpu::TextureFormat::Rgba8Snorm } else { layer_format };
    let precompiled = cache::pass_precompiled();
    let device_cache = (!refused).then(|| cache::for_device(device)).flatten();
    if let Some(cached) = device_cache.as_ref().and_then(|c| c.get_layer_blur(target_format, precompiled)) {
        return Ok(cached);
    }
    let built = checked_build(device, || layer_blur::Pipeline::new_uncached(device, target_format))?;
    if let Some(c) = &device_cache {
        c.put_layer_blur(target_format, precompiled, built.clone());
    }
    Ok(built)
}

#[cfg(not(target_arch = "wasm32"))]
fn build_scroll_fade_blur(
    device: &wgpu::Device,
    bind_layout: &wgpu::BindGroupLayout,
    uber_key: crate::pipelines::cache::UberKey,
    format: wgpu::TextureFormat,
    layer_format: wgpu::TextureFormat,
    cancelled: &dyn Fn() -> bool,
) -> Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines> {
    let sfb = checked_build(device, || {
        let mut sfb = layers::scroll_fade_blur::ScrollFadeBlurPipelines::new(device, bind_layout, uber_key);
        sfb.ensure_pass1(device, layer_format);
        if cancelled() {
            return None;
        }
        sfb.ensure_pass2(device, format, BlendMode::Normal);
        if layer_format != format && !cancelled() {
            sfb.ensure_pass2(device, layer_format, BlendMode::Normal);
        }
        sfb.drop_shader_modules();
        Some(sfb)
    })
    .ok()
    .flatten();
    if sfb.is_some() {
        crate::pipelines::cache::flush_pipeline_cache_async(device);
    }
    sfb
}

#[cfg(not(target_arch = "wasm32"))]
fn build_blur_atlas(
    device: &wgpu::Device,
    bind_layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
    layer_format: wgpu::TextureFormat,
    cancelled: &dyn Fn() -> bool,
) -> Option<layers::blur_atlas::BlurAtlasPipelines> {
    let ba = checked_build(device, || {
        let mut ba = layers::blur_atlas::BlurAtlasPipelines::new(device, bind_layout);
        ba.ensure_blur(device, layer_format);
        if cancelled() { return None; }
        ba.ensure_for_format(device, format);
        if layer_format != format && !cancelled() { ba.ensure_for_format(device, layer_format); }
        ba.drop_shader_modules();
        Some(ba)
    }).ok().flatten();
    if ba.is_some() { crate::pipelines::cache::flush_pipeline_cache_async(device); }
    ba
}

#[cfg(not(target_arch = "wasm32"))]
fn build_backdrop_blur(
    device: &wgpu::Device,
    bind_layout: &wgpu::BindGroupLayout,
    uber_key: crate::pipelines::cache::UberKey,
    format: wgpu::TextureFormat,
    layer_format: wgpu::TextureFormat,
    prefer_backdrop_blit: bool,
    cancelled: &dyn Fn() -> bool,
) -> Option<backdrop_blur::WarmedBackdropBlur> {
    // A cancelled worker stops between the build's steps, so that a renderer that drops waits
    // for one of them at most; what it built so far is dropped with it.
    let (blur, blit) = checked_build(device, || {
        let mut blur = backdrop_blur::WarmedBackdropBlur::new(device, bind_layout, uber_key, layer_format);
        if cancelled() { return None; }
        blur.ensure_composite(device, format);
        if format != layer_format && !cancelled() {
            blur.ensure_composite(device, layer_format);
        }
        blur.drop_shader_module();
        let blit = (prefer_backdrop_blit && !cancelled()).then(|| {
            crate::pass::blit::WarmedBackdropBlit::build_uncached(device, format, layer_format, cancelled)
        });
        Some((blur, blit))
    })
    .ok()
    .flatten()?;
    if !cancelled() && let Some(blit) = blit { blit.publish(device); }
    Some(blur)
}

#[cfg(not(target_arch = "wasm32"))]
fn run_worker(job: WarmJob, prefer_backdrop_blit: bool) {
    let WarmJob {
        device,
        layout,
        bind_layout,
        mut shader,
        uber_key,
        format,
        layer_format,
        vertex_entry,
        plan,
        cancel,
        link,
        rest,
        sender,
        timing,
        #[cfg(any(test, feature = "test-hooks"))]
        refuse,
        #[cfg(any(test, feature = "test-hooks"))]
        on_step,
        #[cfg(any(test, feature = "test-hooks"))]
        on_build,
    } = job;
    let cancelled = || cancel.load(Ordering::Acquire);
    pace::lower();
    // Nothing is compiled while the window still draws: the launch's frames and whatever the
    // app loads behind them come first.
    if !pace::rest(&link, &cancel, rest.0, rest.1) { return; }
    let wall_start = rune_core::time::now();
    let cpu_start = crate::host::thread_cpu();

    // Run every requested bit independently so default FXC-free primary prewarm (`ISOLATION`,
    // `PLUS_LIGHTER`, `LAYER_BLUR`, `BACKDROP_BLUR`) triggers zero WGSL-only FXC compiles, and an
    // early frame claiming `ISOLATION` or `LAYER_BLUR` never skips explicitly requested secondary
    // bits (`AFFINE`, `MASK`, `SCROLL_FADE_BLUR`).
    for effect in [
        PrewarmEffects::ISOLATION,
        PrewarmEffects::PLUS_LIGHTER,
        PrewarmEffects::LAYER_BLUR,
        PrewarmEffects::BACKDROP_BLUR,
        PrewarmEffects::AFFINE,
        PrewarmEffects::MASK,
        PrewarmEffects::SCROLL_FADE_BLUR,
    ] {
        if !plan.contains(effect) { continue; }
        if cancelled() { break; }
        // A frame that waited for the effect before lent this thread its priority (`pace::lift`).
        pace::lower();
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = &on_step { hook(); }
        if cancelled() { break; }
        // A frame that needed the effect first builds it itself.
        if !link.start(effect) { continue; }
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = &on_build { hook(); }
        let mut part = WarmedEffects {
            reported: effect,
            #[cfg(any(test, feature = "test-hooks"))]
            refused: refuse,
            ..WarmedEffects::default()
        };
        if effect == PrewarmEffects::ISOLATION {
            part.isolation = Some(build_isolation(
                &device, &layout, &mut shader, uber_key, format, layer_format, vertex_entry,
                #[cfg(any(test, feature = "test-hooks"))] refuse,
            ));
        } else if effect == PrewarmEffects::PLUS_LIGHTER {
            part.plus_lighter = Some(build_plus_lighter(
                &device, &layout, &mut shader, uber_key, layer_format, vertex_entry,
                #[cfg(any(test, feature = "test-hooks"))] refuse,
            ));
        } else if effect == PrewarmEffects::LAYER_BLUR {
            // Release cloned uber ShaderModule refcount before compiling standalone passes.
            shader = None;
            let primary = build_layer_blur(
                &device, layer_format,
                #[cfg(any(test, feature = "test-hooks"))] refuse,
            );
            let ok = primary.is_ok();
            part.layer_blur = Some(primary);
            // Publish primary Gaussian layer blur immediately, then follow with precompiled DXBC
            // BlurAtlas (FXC-free); WGSL-only ScrollFade::blur stays behind its own opt-in bit.
            if cancelled() || sender.send(part).is_err() { break; }
            if ok && !cancelled() {
                let blur_atlas = build_blur_atlas(&device, &bind_layout, format, layer_format, &cancelled);
                if !cancelled() && blur_atlas.is_some() {
                    let secondary = WarmedEffects { blur_atlas, ..WarmedEffects::default() };
                    if sender.send(secondary).is_err() { break; }
                }
            }
            continue;
        } else if effect == PrewarmEffects::BACKDROP_BLUR {
            shader = None;
            part.backdrop_blur = build_backdrop_blur(&device, &bind_layout, uber_key, format, layer_format, prefer_backdrop_blit, &cancelled);
        } else if effect == PrewarmEffects::AFFINE {
            shader = None;
            part.affine = build_affine(&device, &bind_layout, uber_key, format, layer_format, &cancelled);
        } else if effect == PrewarmEffects::MASK {
            shader = None;
            part.mask = build_mask(&device, &bind_layout, uber_key, format, layer_format, &cancelled);
        } else {
            shader = None;
            part.scroll_fade_blur = build_scroll_fade_blur(&device, &bind_layout, uber_key, format, layer_format, &cancelled);
        }
        // Handed over at once: a frame that waits for this effect waits no longer than its build.
        if cancelled() || sender.send(part).is_err() { break; }
    }
    let wall_ms = wall_start.elapsed().as_secs_f64() * 1e3;
    let cpu_ms = cpu_start
        .zip(crate::host::thread_cpu())
        .and_then(|(a, b)| b.checked_sub(a))
        .and_then(crate::host::cpu_ns)
        .map_or(0.0, |ns| ns / 1e6);
    *timing.lock().unwrap_or_else(|e| e.into_inner()) = Some((wall_ms, cpu_ms));
}

impl Renderer {
    /// Starts the background worker that compiles the named, still-unbuilt effect pipelines
    /// ([`PrewarmEffects`]) once the window rests.
    ///
    /// Called only after the first frame finishes so startup latency is untouched; subsequent
    /// calls are an O(1) no-op until a `Classic -> Windfoil` shader swap resets the state machine.
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn has_active_effect_warm_worker(&self) -> bool {
        matches!(self.effect_warm.state, State::Warming { .. })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn warm_effects(&mut self, device: &wgpu::Device) {
        if self.is_host_lost_or_terminal_failed() {
            return;
        }
        self.warm_element_shaders(device);
        let wanted = self.effect_warm.wanted;
        let plan = wanted.without(self.built_effects());
        let effects = step(&mut self.effect_warm.state, Event::FirstFrameFinished { has_work: !plan.is_empty() });
        if !self.effect_warm.apply_effects(effects) {
            self.take_pinned();
            self.maybe_drop_startup_shader_modules(device);
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let link = Arc::new(pace::Link::default());
        let (sender, receiver) = mpsc::channel();
        let job = WarmJob {
            device: device.clone(),
            layout: self.layout.clone(),
            bind_layout: self.bind_layout.clone(),
            shader: plan.needs_uber_shader().then(|| self.shader.clone()).flatten(),
            uber_key: self.uber_key,
            format: self.format,
            layer_format: self.layer_format(),
            vertex_entry: self.vertex_entry,
            plan,
            cancel: cancel.clone(),
            link: link.clone(),
            rest: self.effect_warm.rest,
            sender,
            timing: self.effect_warm.timing.clone(),
            #[cfg(any(test, feature = "test-hooks"))]
            refuse: self.breakers.refuse,
            #[cfg(any(test, feature = "test-hooks"))]
            on_step: self.effect_warm.on_step.clone(),
            #[cfg(any(test, feature = "test-hooks"))]
            on_build: self.effect_warm.on_build.clone(),
        };
        let prefer_backdrop_blit = self.prefer_backdrop_blit;
        let spawned = std::thread::Builder::new()
            .name("rune-effect-warm".into())
            .spawn(move || {
                #[cfg(target_vendor = "apple")]
                objc2::rc::autoreleasepool(|_| run_worker(job, prefer_backdrop_blit));
                #[cfg(not(target_vendor = "apple"))]
                run_worker(job, prefer_backdrop_blit);
            });
        let next = match spawned {
            Ok(thread) => Event::WorkerSpawned { cancel, receiver, thread },
            Err(_) => Event::SpawnFailed,
        };
        let effects = step(&mut self.effect_warm.state, next);
        self.effect_warm.apply_effects(effects);
        if matches!(self.effect_warm.state, State::Warming { .. }) {
            self.effect_warm.link = Some(link);
        } else {
            self.take_pinned();
            self.maybe_drop_startup_shader_modules(device);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn warm_effects(&mut self, _device: &wgpu::Device) {}

    /// The effects whose pipelines this renderer has built (or tried to), by any path.
    #[cfg(not(target_arch = "wasm32"))]
    fn built_effects(&self) -> PrewarmEffects {
        let mut built = PrewarmEffects::NONE;
        for feature in [breaker::Feature::Isolation, breaker::Feature::PlusLighter, breaker::Feature::LayerBlur] {
            if !matches!(self.breakers.health(feature), breaker::Health::Untried) { built |= effect_of(feature); }
        }
        if self.backdrop_blur.is_some() { built |= PrewarmEffects::BACKDROP_BLUR; }
        if self.layers.affine.is_some() { built |= PrewarmEffects::AFFINE; }
        if self.layers.mask.is_some() { built |= PrewarmEffects::MASK; }
        if self.layers.scroll_fade_blur.pipelines.is_some() { built |= PrewarmEffects::SCROLL_FADE_BLUR; }
        built
    }

    /// Called once per prepared frame: tells an in-flight worker the window still draws,
    /// non-blockingly takes in what it has handed over, drops any warmed pipelines whose feature
    /// was already compiled synchronously, and reaps finished worker handles.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_effect_warm(&mut self) {
        if let Some(link) = &self.effect_warm.link { link.frame(); }
        self.effect_warm.poll();
        let built = self.built_effects();
        let ba = self.layers.blur_atlas.pipelines.is_some();
        match &mut self.effect_warm.state {
            State::Warming { .. } => self.effect_warm.partial.prune(built, ba),
            State::Ready(warmed) => warmed.prune(built, ba),
            State::Idle | State::Consumed => {}
        }
        self.effect_warm.finish_if_empty();
    }

    #[cfg(target_arch = "wasm32")]
    pub fn poll_effect_warm(&mut self) {}

    /// Drops retained `wgpu::ShaderModule`s (and DX12 HAL `shader_cache` COM blobs) once per
    /// shader as soon as both pinned-pipeline compilation and post-first-frame `effect_warm`
    /// have settled (`State::Ready(_) | State::Consumed`).
    ///
    /// Never fires while `effect_warm` is `Idle` or `Warming` so startup warming does not
    /// recompile the uber shader from WGSL.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn maybe_drop_startup_shader_modules(&mut self, device: &wgpu::Device) {
        if self.pinned.is_none()
            || self.pinned_building.is_building()
            || !matches!(self.effect_warm.state, State::Ready(_) | State::Consumed)
        {
            return;
        }
        if self.effect_warm.step_startup_shader_drop(StartupShaderDropEvent::Settled)
            == StartupShaderDropEffect::DropShaderModules
        {
            self.drop_shader_modules();
            #[cfg(target_os = "windows")]
            if should_fallback_clear_dx12_shader_cache(
                self.host_hooks.is_some(),
                self.uploads.device.is_some(),
            ) {
                Self::clear_dx12_shader_cache(device);
            }
            #[cfg(not(target_os = "windows"))]
            let _ = device;
        }
    }

    /// Harvests a warmed feature pipeline for `breaker`, returning its error-scope verdict if the
    /// worker built it (waiting for the rest of a build it is in the middle of,
    /// `EffectWarm::warmed_for`), or `None` to fall back to synchronous compilation.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn harvest_warmed_feature(
        &mut self,
        device: &wgpu::Device,
        feature: breaker::Feature,
    ) -> Option<breaker::Verdict> {
        #[cfg(any(test, feature = "test-hooks"))]
        let refuse = self.breakers.refuse;
        let warmed = self.effect_warm.warmed_for(effect_of(feature))?;
        // If a test enabled refusal for this feature after the worker already built a valid
        // pipeline, drop the stale warmed entry so synchronous build exercises refusal.
        #[cfg(any(test, feature = "test-hooks"))]
        if refuse == Some(feature) && warmed.refused != Some(feature) {
            match feature {
                breaker::Feature::Isolation => { warmed.isolation = None; }
                breaker::Feature::PlusLighter => { warmed.plus_lighter = None; }
                breaker::Feature::LayerBlur => { warmed.layer_blur = None; }
            }
            self.effect_warm.finish_if_empty();
            return None;
        }
        let verdict = match feature {
            breaker::Feature::Isolation => {
                let result = warmed.isolation.take()?;
                let affine = warmed.affine.take();
                let mask = warmed.mask.take();
                let layer_fmt = self.layer_format();
                match result {
                    Ok(iso) => {
                        if layer_fmt != self.format && !self.extra.iter().any(|(f, _)| *f == layer_fmt) {
                            self.extra.push((layer_fmt, iso.target));
                        }
                        for (fmt, pipe) in iso.composites {
                            if !self.layers.pipelines.iter().any(|(f, _)| *f == fmt) {
                                self.layers.pipelines.push((fmt, pipe));
                            }
                        }
                        if self.layers.affine.is_none() {
                            self.layers.affine = affine;
                        }
                        if self.layers.mask.is_none() {
                            self.layers.mask = mask;
                        }
                        let formats: Vec<_> = [self.format]
                            .into_iter()
                            .chain(self.extra.iter().map(|(f, _)| *f))
                            .collect();
                        for fmt in formats {
                            self.add_layer_format(device, fmt);
                        }
                        breaker::Verdict::Now(None)
                    }
                    Err(why) => breaker::Verdict::Now(Some(why)),
                }
            }
            breaker::Feature::PlusLighter => {
                let result = warmed.plus_lighter.take()?;
                match result {
                    Ok(pair) => {
                        self.layers.additive = Some(pair);
                        breaker::Verdict::Now(None)
                    }
                    Err(why) => breaker::Verdict::Now(Some(why)),
                }
            }
            breaker::Feature::LayerBlur => {
                let result = warmed.layer_blur.take()?;
                let scroll_fade_blur = warmed.scroll_fade_blur.take();
                match result {
                    Ok(pipe) => {
                        self.layers.blur = Some(pipe);
                        if self.layers.scroll_fade_blur.pipelines.is_none() {
                            self.layers.scroll_fade_blur.pipelines = scroll_fade_blur;
                        }
                        breaker::Verdict::Now(None)
                    }
                    Err(why) => breaker::Verdict::Now(Some(why)),
                }
            }
        };
        self.effect_warm.finish_if_empty();
        Some(verdict)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn harvest_warmed_feature(
        &mut self,
        _device: &wgpu::Device,
        _feature: breaker::Feature,
    ) -> Option<breaker::Verdict> {
        None
    }

    /// Harvests pre-compiled affine layer pipelines, atomically claiming `PrewarmEffects::AFFINE`
    /// (or waiting for an in-flight `AFFINE` build) so the UI thread and worker never compile it twice.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn harvest_warmed_affine(&mut self) -> Option<layers::affine::AffinePipelines> {
        let affine = self.effect_warm.warmed_for(PrewarmEffects::AFFINE)?.affine.take();
        self.effect_warm.finish_if_empty();
        affine
    }

    /// Harvests pre-compiled linear-mask layer pipelines, atomically claiming `PrewarmEffects::MASK`
    /// (or waiting for an in-flight `MASK` build) so the UI thread and worker never compile it twice.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn harvest_warmed_mask(&mut self) -> Option<layers::mask::MaskPipelines> {
        let mask = self.effect_warm.warmed_for(PrewarmEffects::MASK)?.mask.take();
        self.effect_warm.finish_if_empty();
        mask
    }

    /// Harvests pre-compiled `ScrollFade::blur` pipelines, atomically claiming
    /// `PrewarmEffects::SCROLL_FADE_BLUR` (or waiting for an in-flight build) without claiming
    /// `PrewarmEffects::LAYER_BLUR`, so the UI thread and worker never compile it twice.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn harvest_warmed_scroll_fade_blur(
        &mut self,
    ) -> Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines> {
        let sfb = self
            .effect_warm
            .warmed_for(PrewarmEffects::SCROLL_FADE_BLUR)?
            .scroll_fade_blur
            .take();
        self.effect_warm.finish_if_empty();
        sfb
    }

    /// Non-blockingly installs pre-compiled `BlurAtlasPipelines` (respecting `refuse_blur_atlas`)
    /// and validates any extra active formats.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn try_harvest_warmed_blur_atlas(&mut self, device: &wgpu::Device) -> bool {
        #[cfg(any(test, feature = "test-hooks"))]
        if self.breakers.refuse_blur_atlas {
            if let Some(w) = self.effect_warm.peek_warmed() { w.blur_atlas = None; }
            self.effect_warm.finish_if_empty();
            return false;
        }
        let Some(ba) = self.effect_warm.peek_warmed().and_then(|w| w.blur_atlas.take()) else {
            return false;
        };
        self.effect_warm.finish_if_empty();
        let extra_fmts: Vec<_> = self.layers.explicit_formats.iter().copied()
            .chain(self.extra.iter().map(|&(f, _)| f)).collect();
        let mut ba = ba;
        let ok = checked_build(device, || {
            for fmt in &extra_fmts { ba.ensure_for_format(device, *fmt); }
        }).is_ok();
        if !ok { return false; }
        self.layers.blur_atlas.pipelines = Some(ba);
        true
    }

    /// Harvests pre-compiled `BackdropBlur` pipelines if the worker built them (waiting for the
    /// rest of a build it is in the middle of, `EffectWarm::warmed_for`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn harvest_warmed_backdrop_blur(&mut self) -> Option<backdrop_blur::WarmedBackdropBlur> {
        let warmed = self.effect_warm.warmed_for(PrewarmEffects::BACKDROP_BLUR)?;
        let blur = warmed.backdrop_blur.take();
        self.effect_warm.finish_if_empty();
        blur
    }

    #[cfg(target_arch = "wasm32")]
    pub fn harvest_warmed_backdrop_blur(&mut self) -> Option<backdrop_blur::WarmedBackdropBlur> {
        None
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn wait_effect_warm(&mut self) {
        self.effect_warm.wait();
    }

    /// Names the optional effect GPU pipelines this renderer compiles in the background before
    /// their first use ([`PrewarmEffects`]): isolated layers (`Rgba16Float`),
    /// `Blend::PlusLighter`, Gaussian layer blur, and `El::backdrop_blur`. `true` names all four.
    ///
    /// Defaults to none, so a renderer pays no background compilation CPU, driver memory, or
    /// worker thread for effects it never draws. On native targets, the named pipelines that
    /// are still unbuilt compile once on a low-priority worker thread after the first frame
    /// completes and the window has drawn no frame for 300 ms (1 s at most; one-shot
    /// `render_runtime_to_offscreen` calls never start it). A frame that draws a named effect
    /// before the worker began it compiles it itself, once; a frame that meets the worker in the
    /// middle of it waits for the rest of that compile. Ignored on `wasm32`, which always
    /// compiles lazily on first use.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use rune_render::{OFFSCREEN_FORMAT, PrewarmEffects, Renderer};
    ///
    /// fn renderer_with_blur(device: &wgpu::Device) -> Renderer {
    ///     let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    ///     renderer.set_prewarm_effects(PrewarmEffects::BACKDROP_BLUR);
    ///     assert_eq!(renderer.prewarm_effects(), PrewarmEffects::BACKDROP_BLUR);
    ///     renderer
    /// }
    /// ```
    pub fn set_prewarm_effects(&mut self, effects: impl Into<PrewarmEffects>) {
        self.effect_warm.set_wanted(effects.into());
    }

    /// The effects this renderer compiles ahead of their first use
    /// ([`Self::set_prewarm_effects`]); none by default.
    pub fn prewarm_effects(&self) -> PrewarmEffects {
        self.effect_warm.wanted
    }

    /// Hidden benchmark hook: triggers post-first-frame effect warming explicitly.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn bench_trigger_effect_warm(&mut self, device: &wgpu::Device) {
        self.warm_effects(device);
    }

    /// Hidden benchmark hook: waits for any in-flight effect warming worker to finish.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn bench_wait_effect_warm(&mut self) {
        self.effect_warm.wait();
    }

    /// Hidden benchmark hook: waits for any in-flight pinned-pipeline worker to finish.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn bench_wait_pinned(&mut self) {
        self.wait_pinned();
    }

    /// Hidden benchmark hook: returns a shared handle holding the worker's `(wall_ms, cpu_ms)`.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn bench_effect_warm_timing(&self) -> Arc<Mutex<Option<(f64, f64)>>> {
        self.effect_warm.timing.clone()
    }

    /// Hidden benchmark hook: calibrates the Windows thread-cycle clock before measuring worker CPU.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn bench_calibrate_cpu_clock() {
        #[cfg(windows)]
        crate::host::calibrate_cpu_clock();
    }
}
