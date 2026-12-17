//! Circuit breakers for the pipelines a renderer builds the first time a frame needs them: an
//! isolated layer's (its `Rgba16Float` target's and the composites), `Blend::PlusLighter`'s, and
//! the layer blur's. A pipeline the device refused poisons the command encoder that sets it,
//! and with it the whole frame, so each is built inside error scopes and used only once the
//! device has taken it. One it refused is dropped and not built again, and frames draw without
//! it: an isolated group straight into its parent, a dissolve as source-over, a blur unblurred.
//!
//! A native device answers at once. A browser's error scopes answer a little later, so on the
//! web a frame or two draw that fallback while the answer comes (`Renderer::checking_gpu`).

use std::sync::{Arc, Mutex};
use rune_core::machine::{Attempt, Effects, Seq};
use super::{Blend, Renderer};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    /// Isolated layers: the uber pipeline for their `Rgba16Float` targets and the composites.
    Isolation,
    /// `Blend::PlusLighter` layers' pipelines.
    PlusLighter,
    /// The layer blur's pipelines.
    LayerBlur,
}

/// A browser's answer to a check, once it comes: the error it caught, or none.
pub type Answer = Arc<Mutex<Option<Option<String>>>>;

/// What the device said about a build.
pub enum Verdict {
    /// It answered at once: the error it caught, or none.
    Now(Option<String>),
    /// It will answer here.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Later(Answer),
}

#[derive(Default)]
pub enum Health {
    /// Not built.
    #[default]
    Untried,
    /// Built; waiting on the browser to say whether the device took it.
    Checking { attempt: Attempt, answer: Answer },
    /// The device took it.
    Working,
    /// The device refused it: dropped, and not built again for this shader.
    Broken,
}

pub enum Event {
    /// A frame needs it.
    Wanted,
    /// It was built, with what the device said.
    Built(Verdict),
    /// The browser answered the check `attempt`.
    Answered { attempt: Attempt, error: Option<String> },
    /// The uber shader changed (`variant::Uber`); what was built from the old one goes.
    ShaderChanged,
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Build it in error scopes and send `Built`.
    Build,
    /// Drop what was built.
    Drop,
    /// Say once that it can't draw here, and why.
    Report(String),
}

impl Health {
    pub fn step(&mut self, seq: &mut Seq, event: Event) -> Effects<Effect> {
        match (&*self, event) {
            (Health::Untried, Event::Wanted) => Effects::one(Effect::Build),
            (Health::Untried, Event::Built(Verdict::Later(answer))) => {
                *self = Health::Checking { attempt: seq.next(), answer };
                Effects::none()
            }
            (Health::Untried, Event::Built(Verdict::Now(error))) => self.settle(error),
            (Health::Checking { attempt, .. }, Event::Answered { attempt: answered, error }) if *attempt == answered => self.settle(error),
            (Health::Untried, Event::ShaderChanged) => Effects::none(),
            (_, Event::ShaderChanged) => {
                *self = Health::Untried;
                Effects::one(Effect::Drop)
            }
            _ => Effects::none(),
        }
    }

    fn settle(&mut self, error: Option<String>) -> Effects<Effect> {
        match error {
            None => { *self = Health::Working; Effects::none() }
            Some(why) => { *self = Health::Broken; Effects::two(Effect::Drop, Effect::Report(why)) }
        }
    }

    pub fn working(&self) -> bool { matches!(self, Health::Working) }

    /// The browser's answer to the check under way, if it has come.
    pub fn answered(&self) -> Option<Event> {
        let Health::Checking { attempt, answer } = self else { return None };
        let error = answer.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        Some(Event::Answered { attempt: *attempt, error })
    }
}

/// The renderer's breakers, one per lazily built feature.
#[derive(Default)]
pub struct Breakers {
    seq: Seq,
    isolation: Health,
    plus_lighter: Health,
    layer_blur: Health,
    /// Batched blur-atlas pipelines validated alongside `Feature::LayerBlur`; refusal falls back
    /// cleanly to own-target `Disposition::Render` + `layer_blur::Pipeline` so layers still blur.
    pub blur_atlas: Health,
    /// Tests: build this feature's pipelines broken, as a device that refuses them would.
    #[cfg(any(test, feature = "test-hooks"))]
    pub refuse: Option<Feature>,
    /// Tests: build only `BlurAtlasPipelines` broken while `Feature::LayerBlur` succeeds.
    #[cfg(any(test, feature = "test-hooks"))]
    pub refuse_blur_atlas: bool,
}

impl Breakers {
    pub fn health(&self, feature: Feature) -> &Health {
        match feature {
            Feature::Isolation => &self.isolation,
            Feature::PlusLighter => &self.plus_lighter,
            Feature::LayerBlur => &self.layer_blur,
        }
    }

    pub fn step(&mut self, feature: Feature, event: Event) -> Effects<Effect> {
        let health = match feature {
            Feature::Isolation => &mut self.isolation,
            Feature::PlusLighter => &mut self.plus_lighter,
            Feature::LayerBlur => &mut self.layer_blur,
        };
        health.step(&mut self.seq, event)
    }

    pub fn step_blur_atlas(&mut self, event: Event) -> Effects<Effect> {
        self.blur_atlas.step(&mut self.seq, event)
    }

    /// Resets every lazy feature breaker back to `Untried` when `Renderer::layer_format` changes.
    pub fn reset_all(&mut self) {
        self.isolation = Health::Untried;
        self.plus_lighter = Health::Untried;
        self.layer_blur = Health::Untried;
        self.blur_atlas = Health::Untried;
    }

    /// Whether a check is waiting on the browser, which wakes the web host when answered.
    pub fn checking(&self) -> bool {
        [&self.isolation, &self.plus_lighter, &self.layer_blur, &self.blur_atlas]
            .iter()
            .any(|h| matches!(h, Health::Checking { .. }))
    }

    /// Non-destructive check for whether any pending browser check already has an answer.
    #[cfg(target_arch = "wasm32")]
    pub fn has_answer(&self) -> bool {
        [&self.isolation, &self.plus_lighter, &self.layer_blur, &self.blur_atlas].iter().any(|h| {
            matches!(h, Health::Checking { answer, .. } if answer.lock().unwrap_or_else(|e| e.into_inner()).is_some())
        })
    }
}

const FEATURES: [Feature; 3] = [Feature::Isolation, Feature::PlusLighter, Feature::LayerBlur];

impl Renderer {
    /// Whether an async browser error-scope check (primary uber shader or lazy feature breaker)
    /// is still waiting for `popErrorScope()` to resolve.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-hooks"))), allow(dead_code))]
    pub fn checking_gpu(&self) -> bool {
        self.breakers.checking()
            || self.uber_check.checking()
            || self.layers.element_shaders.as_ref().is_some_and(super::element_shader::Cache::checking)
    }

    /// Advances any lazy feature breakers whose async browser error-scope check has answered,
    /// without encoding a GPU frame. Returns `true` when at least one breaker settled.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-hooks"))), allow(dead_code))]
    pub fn poll_breaker_checks(&mut self, device: &rune_gpu::Device) -> bool {
        let mut settled = false;
        for feature in FEATURES {
            if let Some(answer) = self.breakers.health(feature).answered() {
                self.run_breaker(device, feature, answer);
                settled = true;
            }
        }
        if let Some(answer) = self.breakers.blur_atlas.answered() {
            self.run_blur_atlas_breaker(device, answer);
            settled = true;
        }
        if let Some(cache) = &mut self.layers.element_shaders {
            #[cfg(target_arch = "wasm32")]
            { settled |= cache.poll_checks(); }
            #[cfg(not(target_arch = "wasm32"))]
            { settled |= cache.poll_worker(&mut self.element_shader_worker); }
        }
        settled
    }

    /// Takes the answers that came since the last frame, then builds what `wanted` needs.
    pub fn check_features(&mut self, device: &rune_gpu::Device, wanted: impl Fn(Feature) -> bool) {
        self.check_features_impl::<true>(device, wanted);
    }

    /// Internal non-registering form used by `layers/prepare.rs` (already behind
    /// `LAYER_EFFECTS_HOOK`) so isolation-only paths never root `register_layer_effects()`.
    #[cfg(any(feature = "layer-effects", test))]
    pub(crate) fn check_features_inner(
        &mut self,
        device: &rune_gpu::Device,
        wanted: impl Fn(Feature) -> bool,
    ) {
        self.check_features_impl::<false>(device, wanted);
    }

    fn check_features_impl<const REGISTER: bool>(
        &mut self,
        device: &rune_gpu::Device,
        wanted: impl Fn(Feature) -> bool,
    ) {
        for feature in FEATURES {
            if let Some(answer) = self.breakers.health(feature).answered() {
                self.run_breaker(device, feature, answer);
            }
            if wanted(feature) {
                if REGISTER {
                    if feature == Feature::LayerBlur {
                        super::layers::register_layer_effects();
                    } else {
                        super::layers::register_layer_isolation();
                    }
                }
                self.run_breaker(device, feature, Event::Wanted);
            }
        }
        if let Some(answer) = self.breakers.blur_atlas.answered() {
            self.run_blur_atlas_breaker(device, answer);
        }
        if wanted(Feature::LayerBlur) && self.breakers.health(Feature::LayerBlur).working() {
            self.run_blur_atlas_breaker(device, Event::Wanted);
        }
    }

    /// Validates `BlurAtlasPipelines` in its own error scope so refusal falls back to own-target
    /// `layer_blur::Pipeline` without poisoning `Feature::LayerBlur`.
    pub(crate) fn run_blur_atlas_breaker(&mut self, device: &rune_gpu::Device, event: Event) {
        let was_working = self.breakers.blur_atlas.working();
        let mut queue: std::collections::VecDeque<Effect> = self.breakers.step_blur_atlas(event).into_iter().collect();
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::Build => {
                    #[cfg(not(target_arch = "wasm32"))]
                    if self.try_harvest_warmed_blur_atlas(device) {
                        queue.extend(self.breakers.step_blur_atlas(Event::Built(Verdict::Now(None))));
                        continue;
                    }
                    #[cfg(target_arch = "wasm32")]
                    let wake = self.uber_check_wake.clone();
                    #[cfg(target_arch = "wasm32")]
                    let v = checked(device, &wake, || self.build_blur_atlas_pipelines(device));
                    #[cfg(not(target_arch = "wasm32"))]
                    let v = checked(device, || self.build_blur_atlas_pipelines(device));
                    queue.extend(self.breakers.step_blur_atlas(Event::Built(v)));
                }
                Effect::Drop => {
                    if let Some(h) = super::layers::hooks::shader_effects() {
                        (h.clear_blur_atlas_all)(&mut self.layers);
                    }
                }
                Effect::Report(why) => report_blur_atlas(device, &why),
            }
        }
        if !was_working && self.breakers.blur_atlas.working() {
            self.cache_validated_blur_atlas_pipelines(device);
        }
    }

    /// Publishes validated `BlurAtlasPipelines` into `DevicePipelineCache` only after the GPU
    /// error scope confirms zero errors (`Verdict::Now(None)` / `Event::Answered { error: None }`).
    fn cache_validated_blur_atlas_pipelines(&self, device: &rune_gpu::Device) {
        #[cfg(any(feature = "layer-effects", test))]
        {
            let Some(ba) = self.layers.blur_atlas.pipelines.as_ref() else { return };
            let layer_fmt = self.layer_format();
            let main_fmt = self.format;
            if let Some(c) = super::pipelines::cache::for_device(device)
                && c.get_blur_atlas(self.uber_key, layer_fmt, main_fmt).is_none()
            {
                let mut to_cache = ba.clone();
                to_cache.drop_shader_modules();
                c.put_blur_atlas(self.uber_key, layer_fmt, main_fmt, to_cache);
            }
        }
        #[cfg(not(any(feature = "layer-effects", test)))]
        let _ = device;
    }

    fn build_blur_atlas_pipelines(&mut self, device: &rune_gpu::Device) {
        if let Some(h) = super::layers::hooks::shader_effects() {
            (h.build_blur_atlas_pipelines)(self, device);
        } else {
            debug_assert!(
                false,
                "BlurAtlasPipelines built without LAYER_SHADER_EFFECTS_HOOK registered"
            );
        }
    }

    #[cfg(any(feature = "layer-effects", test))]
    pub(crate) fn build_blur_atlas_pipelines_impl(&mut self, device: &rune_gpu::Device) {
        #[cfg(any(test, feature = "test-hooks"))]
        let refused = self.breakers.refuse_blur_atlas;
        #[cfg(not(any(test, feature = "test-hooks")))]
        let refused = false;
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        let blur_fmt = if refused { rune_gpu::TextureFormat::Rgba8Snorm } else { layer_fmt };
        let comp_main = if refused { rune_gpu::TextureFormat::Rgba8Snorm } else { main_fmt };
        if !refused
            && self.layers.blur_atlas.pipelines.is_none()
            && let Some(cached) = super::pipelines::cache::for_device(device)
                .and_then(|c| c.get_blur_atlas(self.uber_key, layer_fmt, main_fmt))
        {
            self.layers.blur_atlas.pipelines = Some(cached);
        }
        let cache = self
            .layers
            .blur_atlas
            .pipelines
            .get_or_insert_with(|| super::layers::blur_atlas::BlurAtlasPipelines::new_with_key(device, &self.bind_layout, self.uber_key));
        cache.ensure_blur(device, blur_fmt);
        cache.ensure_for_format(device, comp_main);
        cache.ensure_for_format(device, blur_fmt);
        if !refused {
            for fmt in self
                .layers
                .explicit_formats
                .iter()
                .copied()
                .chain(self.extra.iter().map(|&(f, _)| f))
            {
                cache.ensure_for_format(device, fmt);
            }
        }
    }

    /// Validates an extra surface/target format for already-working `BlurAtlasPipelines` inside
    /// error scopes; on refusal, drops `BlurAtlasPipelines` and falls back to own-target blur.
    #[cfg(any(feature = "layer-effects", test))]
    pub(crate) fn ensure_blur_atlas_format_checked(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) {
        if !self.breakers.blur_atlas.working() || self.layers.blur_atlas.pipelines.is_none() {
            return;
        }
        if self.layers.blur_atlas.pipelines.as_ref().is_some_and(|p| p.get_composite(format).is_some()) {
            return;
        }
        let verdict = checked_sync_scopes(device, || {
            if let Some(ba) = &mut self.layers.blur_atlas.pipelines {
                ba.ensure_for_format(device, format);
            }
        });
        if let Verdict::Now(Some(why)) = verdict {
            self.layers.blur_atlas.clear_all();
            self.breakers.blur_atlas = Health::Broken;
            report_blur_atlas(device, &why);
        }
    }

    /// The uber shader changed: the features built from it are built again, and checked again,
    /// when a frame next needs them.
    pub fn shader_changed(&mut self, device: &rune_gpu::Device) {
        self.effect_warm.shader_changed();
        // When `LAYER_EFFECTS_HOOK` is unset, no layer breaker can have left `Health::Untried`,
        // so `Event::ShaderChanged` emits zero effects. Gating here lets Thin LTO dead-strip
        // `run_breaker` and `run_blur_atlas_breaker` from flat apps that never build layers.
        if super::layers::hooks::get().is_none() {
            return;
        }
        for feature in FEATURES { self.run_breaker(device, feature, Event::ShaderChanged); }
        self.run_blur_atlas_breaker(device, Event::ShaderChanged);
    }

    /// Steps `feature`'s breaker on `event` and carries out what it asks, until nothing is left.
    fn run_breaker(&mut self, device: &rune_gpu::Device, feature: Feature, event: Event) {
        let mut queue: std::collections::VecDeque<Effect> = self.breakers.step(feature, event).into_iter().collect();
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::Build => {
                    #[cfg(target_arch = "wasm32")]
                    let wake = self.uber_check_wake.clone();
                    let verdict = self.harvest_warmed_feature(device, feature)
                        .unwrap_or_else(|| {
                            #[cfg(target_arch = "wasm32")]
                            let v = checked(device, &wake, || self.build_feature(device, feature));
                            #[cfg(not(target_arch = "wasm32"))]
                            let v = checked(device, || self.build_feature(device, feature));
                            if matches!(v, Verdict::Now(None)) {
                                self.cache_feature_pipelines(device, feature);
                            }
                            v
                        });
                    queue.extend(self.breakers.step(feature, Event::Built(verdict)));
                }
                Effect::Drop => self.drop_feature(feature),
                Effect::Report(why) => report(device, feature, &why),
            }
        }
    }

    fn build_feature(&mut self, device: &rune_gpu::Device, feature: Feature) {
        use super::pipelines::cache;
        // `Rgba8Snorm` never allows `RENDER_ATTACHMENT`, so every pipeline fails validation
        // regardless of blend state or passthrough bytecode.
        #[cfg(any(test, feature = "test-hooks"))]
        let refused = self.breakers.refuse == Some(feature);
        #[cfg(not(any(test, feature = "test-hooks")))]
        let refused = false;
        let layer_fmt = self.layer_format();
        let format = if refused { rune_gpu::TextureFormat::Rgba8Snorm } else { layer_fmt };
        let device_cache = (!refused).then(|| cache::for_device(device)).flatten();
        match feature {
            Feature::Isolation => {
                if refused || (layer_fmt != self.format && !self.extra.iter().any(|(f, _)| *f == layer_fmt)) {
                    let key = cache::UberPipelineKey {
                        uber: self.uber_key,
                        format,
                        vertex_entry: self.vertex_entry,
                        blend: Blend::SourceOver,
                    };
                    let mut shader = self.shader.clone();
                    let pipeline = device_cache
                        .as_ref()
                        .and_then(|c| c.get_uber_pipeline(key))
                        .unwrap_or_else(|| Self::build_uber_pipeline_lazy(device, self.uber_key, &self.layout, &mut shader, format, self.vertex_entry, Blend::SourceOver).0);
                    if !refused && self.shader.is_none() {
                        self.shader = shader;
                    }
                    if !refused && layer_fmt != self.format && !self.extra.iter().any(|(f, _)| *f == layer_fmt) {
                        self.extra.push((layer_fmt, pipeline));
                    }
                }
                let formats: Vec<_> = [self.format].into_iter().chain(self.extra.iter().map(|(f, _)| *f)).collect();
                for fmt in formats { self.add_layer_format(device, fmt); }
            }
            Feature::PlusLighter => {
                let primary_key = cache::UberPipelineKey {
                    uber: self.uber_key,
                    format,
                    vertex_entry: self.vertex_entry,
                    blend: Blend::PlusLighter,
                };
                let mut shader = self.shader.clone();
                let primary = device_cache
                    .as_ref()
                    .and_then(|c| c.get_uber_pipeline(primary_key))
                    .unwrap_or_else(|| Self::build_uber_pipeline_lazy(device, self.uber_key, &self.layout, &mut shader, format, self.vertex_entry, Blend::PlusLighter).0);
                let composite = if self.vertex_entry == "vs" {
                    primary.clone()
                } else {
                    let comp_key = cache::UberPipelineKey {
                        uber: self.uber_key,
                        format,
                        vertex_entry: "vs",
                        blend: Blend::PlusLighter,
                    };
                    device_cache
                        .as_ref()
                        .and_then(|c| c.get_uber_pipeline(comp_key))
                        .unwrap_or_else(|| Self::build_uber_pipeline_lazy(device, self.uber_key, &self.layout, &mut shader, format, "vs", Blend::PlusLighter).0)
                };
                if !refused && self.shader.is_none() {
                    self.shader = shader;
                }
                self.layers.additive = Some((primary, composite));
            }
            Feature::LayerBlur => {
                #[cfg(any(feature = "layer-effects", test))]
                {
                    let precompiled = cache::pass_precompiled();
                    let blur = device_cache
                        .as_ref()
                        .and_then(|c| c.get_layer_blur(format, precompiled))
                        .or_else(|| {
                            let h = super::layers::hooks::shader_effects()?;
                            Some((h.new_layer_blur_uncached)(device, format))
                        });
                    debug_assert!(
                        blur.is_some(),
                        "Feature::LayerBlur built without LAYER_SHADER_EFFECTS_HOOK registered"
                    );
                    if let Some(blur) = blur {
                        self.layers.blur = Some(blur);
                    }
                    if !refused {
                        self.run_blur_atlas_breaker(device, Event::Wanted);
                    }
                }
            }
        }
    }

    /// Commits validated pipelines built by `build_feature` into the per-device cache once error
    /// scopes confirm zero GPU errors. Refused builds never reach this path.
    fn cache_feature_pipelines(&self, device: &rune_gpu::Device, feature: Feature) {
        use super::pipelines::cache;
        #[cfg(any(test, feature = "test-hooks"))]
        if self.breakers.refuse == Some(feature) {
            return;
        }
        let Some(c) = cache::for_device(device) else { return };
        if matches!(feature, Feature::Isolation | Feature::PlusLighter)
            && let Some(s) = &self.shader
            && c.get_uber(self.uber_key).is_some_and(|u| u.shader.is_none())
        {
            c.set_uber_shader(self.uber_key, s.clone());
        }
        let layer_fmt = self.layer_format();
        match feature {
            Feature::Isolation => {
                if let Some((_, pipeline)) = self.extra.iter().find(|(f, _)| *f == layer_fmt) {
                    c.put_uber_pipeline(
                        cache::UberPipelineKey {
                            uber: self.uber_key,
                            format: layer_fmt,
                            vertex_entry: self.vertex_entry,
                            blend: Blend::SourceOver,
                        },
                        pipeline.clone(),
                    );
                }
            }
            Feature::PlusLighter => {
                if let Some((primary, composite)) = &self.layers.additive {
                    c.put_uber_pipeline(
                        cache::UberPipelineKey {
                            uber: self.uber_key,
                            format: layer_fmt,
                            vertex_entry: self.vertex_entry,
                            blend: Blend::PlusLighter,
                        },
                        primary.clone(),
                    );
                    if self.vertex_entry != "vs" {
                        c.put_uber_pipeline(
                            cache::UberPipelineKey {
                                uber: self.uber_key,
                                format: layer_fmt,
                                vertex_entry: "vs",
                                blend: Blend::PlusLighter,
                            },
                            composite.clone(),
                        );
                    }
                }
            }
            Feature::LayerBlur => {
                #[cfg(any(feature = "layer-effects", test))]
                if let Some(blur) = &self.layers.blur {
                    c.put_layer_blur(layer_fmt, cache::pass_precompiled(), blur.clone());
                }
            }
        }
    }

    fn drop_feature(&mut self, feature: Feature) {
        let layer_fmt = self.layer_format();
        match feature {
            Feature::Isolation => {
                let explicit = &self.layers.explicit_formats;
                self.extra.retain(|(f, _)| *f != layer_fmt || explicit.contains(f));
                let broken = matches!(self.breakers.isolation, Health::Broken);
                self.drop_layer_pipelines(broken);
            }
            Feature::PlusLighter => self.layers.additive = None,
            Feature::LayerBlur => self.drop_layer_blur(),
        }
    }
}

/// Runs `build` inside synchronous error scopes (`wgpu-core`, shared by native and WebGL2),
/// unconditionally popping all three scopes in reverse order.
fn checked_sync_scopes(device: &rune_gpu::Device, build: impl FnOnce()) -> Verdict {
    let ((), errors) = rune_gpu::health::with_error_scopes(device, build);
    let error = errors.internal.or(errors.memory).or(errors.validation);
    Verdict::Now(error.map(|e| e.to_string()))
}

/// Runs `build` inside error scopes for validation, out-of-memory and internal errors.
#[cfg(not(target_arch = "wasm32"))]
fn checked(device: &rune_gpu::Device, build: impl FnOnce()) -> Verdict {
    checked_sync_scopes(device, build)
}

/// Runs `build` inside the browser's error scopes, which answer later. wgpu's own scopes would
/// panic on an internal error (`platform::web::health`). On WebGL2 (`wgpu-core`, no JS
/// `GPUDevice`), wgpu's thread-local scopes resolve synchronously so refused optional pipelines
/// (such as `Rgba16Float` layers where half-float render targets are absent) still fall back.
#[cfg(target_arch = "wasm32")]
fn checked(device: &rune_gpu::Device, wake: &super::shader_check::WakeSlot, build: impl FnOnce()) -> Verdict {
    let Some(scopes) = crate::host::push_web_scopes(device) else {
        return checked_sync_scopes(device, build);
    };
    build();
    Verdict::Later(super::shader_check::pop_scope_answer(scopes, wake))
}

#[cold]
#[inline(never)]
fn report(device: &rune_gpu::Device, feature: Feature, why: &str) {
    let fallback = match feature {
        Feature::Isolation => "isolated layers draw straight into their parent, without their opacity, blur, clip or turn",
        Feature::PlusLighter => "plus-lighter layers draw source-over",
        Feature::LayerBlur => "layers draw unblurred",
    };
    #[cfg(target_arch = "wasm32")]
    let msg = {
        let msg = format!("a pipeline the GPU refused ({why}) on {}; {fallback}", crate::host::web_device_summary(device));
        web_sys::console::error_1(&format!("rune: {msg}").into());
        msg
    };
    #[cfg(not(target_arch = "wasm32"))]
    let msg = {
        let _ = device;
        let msg = format!("a pipeline the GPU refused ({why}); {fallback}");
        eprintln!("rune: {msg}");
        msg
    };
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Shader,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::ShaderPipelineFallback,
        None,
        &msg,
    );
}

#[cold]
#[inline(never)]
fn report_blur_atlas(device: &rune_gpu::Device, why: &str) {
    let fallback = "batched blur atlas disabled; falling back to per-layer Gaussian blur";
    #[cfg(target_arch = "wasm32")]
    let msg = {
        let msg = format!("a pipeline the GPU refused ({why}) on {}; {fallback}", crate::host::web_device_summary(device));
        web_sys::console::error_1(&format!("rune: {msg}").into());
        msg
    };
    #[cfg(not(target_arch = "wasm32"))]
    let msg = {
        let _ = device;
        let msg = format!("a pipeline the GPU refused ({why}); {fallback}");
        eprintln!("rune: {msg}");
        msg
    };
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Shader,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::ShaderPipelineFallback,
        None,
        &msg,
    );
}
