//! Concrete non-generic [`OverlayHost`], app-inherited [`OverlayDefaults`], and deferred
//! [`OverlayBuilder`] construction from [`OverlaySpec<T>`].

use std::sync::Arc;

use super::{AfterCommittedSlot, AfterHiddenSlot, AfterPresentedSlot, OverlayApp, TypedOverlayApp};
use crate::OverlaySpec;
use crate::el::Tx;
use crate::overlay::{
    OverlayCore, OverlayHandle, PendingOverlay, Placement, Shared, SharedCore, requests, sizing,
};
use crate::runtime::api::CoreConfig;
use crate::runtime::{Env, Runtime, RuntimeCore};
use crate::text::TextSystem;
use crate::app::AppSpec;

/// App-wide runtime defaults inherited by overlays unless overridden on `OverlaySpec`.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct AppOverlayDefaults {
    #[doc(hidden)] pub font_smoothing: crate::FontSmoothing,
    #[doc(hidden)] pub wheel_glide: bool,
    #[doc(hidden)] pub wheel_curve: crate::WheelCurve,
    #[doc(hidden)] pub wheel_line: Option<f32>,
    #[doc(hidden)] pub trackpad_scroll_multiplier: f32,
    #[doc(hidden)] pub trackpad_momentum: Option<bool>,
    #[doc(hidden)] pub in_window_popup_menus: bool,
}

impl Default for AppOverlayDefaults {
    fn default() -> Self {
        Self {
            font_smoothing: crate::FontSmoothing::default(),
            wheel_glide: true,
            wheel_curve: crate::WheelCurve::Chromium,
            wheel_line: None,
            trackpad_scroll_multiplier: 1.0,
            trackpad_momentum: None,
            in_window_popup_menus: false,
        }
    }
}

/// App-level defaults inherited by overlays added dynamically through `AppHandle::overlay`.
#[derive(Clone)]
#[doc(hidden)] pub struct OverlayDefaults {
    pub fonts: &'static [&'static [u8]],
    pub families: (&'static str, &'static str),
    pub poll: Option<Arc<dyn std::any::Any + Send + Sync>>,
    pub app: AppOverlayDefaults,
    pub emoji_family: Option<String>,
    pub prewarm_effects: crate::PrewarmEffects,
    pub prewarm_shaders: Vec<crate::ShaderSpec>,
    pub gpu_loss_latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
}

impl OverlayDefaults {
    #[doc(hidden)] pub fn from_spec<S: 'static>(
        spec: &AppSpec<S>,
        app: AppOverlayDefaults,
        emoji_family: Option<String>,
        prewarm_effects: crate::PrewarmEffects,
        gpu_loss_latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
    ) -> Self {
        Self {
            fonts: spec.fonts,
            families: spec.families,
            poll: spec
                .poll
                .map(|f| Arc::new(f) as Arc<dyn std::any::Any + Send + Sync>),
            app,
            emoji_family,
            prewarm_effects,
            prewarm_shaders: Vec::new(),
            gpu_loss_latch,
        }
    }

    #[doc(hidden)] pub fn with_prewarm_shaders(mut self, specs: Vec<crate::ShaderSpec>) -> Self {
        self.prewarm_shaders = specs;
        self
    }

    #[doc(hidden)] pub fn bare_from_spec<S: 'static>(spec: &AppSpec<S>, app: AppOverlayDefaults) -> Self {
        Self::from_spec(spec, app, None, crate::PrewarmEffects::NONE, None)
    }
}

/// Deferred overlay builder queued by `AppHandle::overlay` and run on the UI thread in the next turn.
#[doc(hidden)] pub type OverlayBuilder =
    Box<dyn FnOnce(&OverlayDefaults) -> Option<Box<dyn PendingOverlay>> + Send>;

/// Allocates a live `OverlayHandle<T>` immediately and pairs it with a deferred builder that
/// constructs its `OverlayHost` on the UI thread against that same shared state.
#[doc(hidden)] pub fn make_pending_overlay<T: 'static>(
    build: impl FnOnce() -> (OverlaySpec<T>, T) + Send + 'static,
) -> (OverlayBuilder, OverlayHandle<T>) {
    crate::overlay::runtime_hooks::register_overlay();
    let (shared, handle) = OverlayHandle::<T>::pending();
    let builder: OverlayBuilder = Box::new(move |defaults| {
        if shared.core.is_closed() {
            return None;
        }
        let (spec, state) = build();
        if shared.core.is_closed() {
            return None;
        }
        Some(Box::new(OverlayHost::from_shared(
            spec, state, defaults, shared,
        )))
    });
    (builder, handle)
}

macro_rules! inherit_overlay_settings {
    ($($method:ident($field:ident: $ty:ty) => $setter:ident;)*) => {
        $(
            #[doc(hidden)] pub fn $method(&mut self, value: $ty) {
                if self.inherited.$field {
                    self.app.rt_mut().$setter(value);
                }
            }
        )*
    };
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct InheritedOverlaySettings {
    font_smoothing: bool,
    wheel_glide: bool,
    wheel_curve: bool,
    wheel_line: bool,
    trackpad_scroll_multiplier: bool,
    trackpad_momentum: bool,
    in_window_popup_menus: bool,
    prewarm_shaders: bool,
}

/// Non-generic overlay host stored in `App::overlays` and `Windows::hosts`.
#[doc(hidden)] pub struct OverlayHost {
    #[doc(hidden)] pub core: OverlayCore,
    #[doc(hidden)] pub app: Box<dyn OverlayApp>,
    inherited: InheritedOverlaySettings,
    /// Requests snapshotted before polling the session lock for a `WaylandSurface::SessionLock`
    /// overlay so a concurrent `lock_session` + `show` cannot race across the two queues.
    #[doc(hidden)] pub staged_requests: Option<requests::Requests>,
}

impl Drop for OverlayHost {
    fn drop(&mut self) {
        self.app.close_updates();
    }
}

struct OverlayRuntimeOverrides {
    font_smoothing: Option<crate::FontSmoothing>,
    wheel_glide: Option<bool>,
    wheel_curve: Option<crate::WheelCurve>,
    wheel_line: Option<Option<f32>>,
    trackpad_scroll_multiplier: Option<f32>,
    trackpad_momentum: Option<bool>,
    in_window_popup_menus: Option<bool>,
    has_prewarm_shaders: bool,
}

struct OverlayCoreConfig {
    name: &'static str,
    at: Placement,
    interactive: bool,
    options: crate::OverlayOptions,
    on_created: Option<Box<dyn FnMut(crate::OverlayCreated)>>,
    macos_level: Option<isize>,
    macos_color_space: crate::MacColorSpace,
    window_backdrop: crate::WindowBackdrop,
    frame_latency: Option<u32>,
    wide_color: bool,
    wide_color_blend: crate::WideColorBlend,
    wide_color_depth: crate::WideColorDepth,
    vsync: bool,
    present_mode: Option<rune_gpu::PresentMode>,
    retain_large_damage: bool,
    layer_cache_budget: Option<u64>,
    keyboard_dispatch: crate::KeyboardDispatch,
    pointer_dispatch: crate::PointerDispatch,
    on_materials: Option<crate::window::shell_hooks::OnMaterials>,
    animate_reveal: bool,
    suspend_during_file_dialog: bool,
    release_after: Option<std::time::Duration>,
    rest_after: std::time::Duration,
    renderer: crate::RendererKind,
    pointer_edge: crate::PointerEdgePolicy,
    sizing: crate::ContentSizing,
    min_size: Option<(f32, f32)>,
    max_size: Option<(f32, f32)>,
    outside_namespace: Option<String>,
    outside_all_outputs: bool,
    outside_layer: Option<crate::WaylandLayer>,
    outside_hole_frame: crate::OutsideHoleFrame,
    on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    wayland_layer: crate::overlay::wayland_layer::WaylandLayerConfig,
    wayland_surface: crate::WaylandSurface,
    prewarm_shaders: Option<Vec<crate::ShaderSpec>>,
}

#[inline(never)]
fn prepare_overlay_runtime(
    runtime: &mut CoreConfig,
    overrides: OverlayRuntimeOverrides,
    defaults: &OverlayDefaults,
) -> (InheritedOverlaySettings, TextSystem) {
    if runtime.emoji_family.is_none() {
        runtime.emoji_family = defaults.emoji_family.clone();
    }
    let inherited = InheritedOverlaySettings {
        font_smoothing: overrides.font_smoothing.is_none(),
        wheel_glide: overrides.wheel_glide.is_none(),
        wheel_curve: overrides.wheel_curve.is_none(),
        wheel_line: overrides.wheel_line.is_none(),
        trackpad_scroll_multiplier: overrides.trackpad_scroll_multiplier.is_none(),
        trackpad_momentum: overrides.trackpad_momentum.is_none(),
        in_window_popup_menus: overrides.in_window_popup_menus.is_none(),
        prewarm_shaders: !overrides.has_prewarm_shaders,
    };
    runtime.font_smoothing = overrides.font_smoothing.unwrap_or(defaults.app.font_smoothing);
    runtime.wheel_glide = overrides.wheel_glide.unwrap_or(defaults.app.wheel_glide);
    runtime.wheel_curve = overrides.wheel_curve.unwrap_or(defaults.app.wheel_curve);
    runtime.wheel_line = overrides.wheel_line.unwrap_or(defaults.app.wheel_line);
    runtime.trackpad_scroll_multiplier = overrides
        .trackpad_scroll_multiplier
        .unwrap_or(defaults.app.trackpad_scroll_multiplier);
    runtime.trackpad_momentum = Some(
        overrides
            .trackpad_momentum
            .or(defaults.app.trackpad_momentum)
            .unwrap_or(crate::runtime::NATIVE_TRACKPAD_MOMENTUM),
    );
    runtime.in_window_popup_menus = overrides
        .in_window_popup_menus
        .unwrap_or(defaults.app.in_window_popup_menus);
    let text = TextSystem::for_window(defaults.fonts, defaults.families);
    crate::app::runtime_init::seed_default_svg_fonts(defaults.fonts, defaults.families);
    (inherited, text)
}

#[inline(never)]
fn configure_overlay_runtime_core(core: &mut RuntimeCore, name: &'static str, has_compositor: bool) {
    core.set_window_key(Some(name));
    core.set_host_trackpad_momentum(cfg!(target_os = "macos"));
    core.track_marks = has_compositor;
}

#[inline(never)]
fn build_overlay_core(
    rt: &mut RuntimeCore,
    shared_core: &Arc<SharedCore>,
    defaults: &OverlayDefaults,
    cfg: OverlayCoreConfig,
) -> OverlayCore {
    rt.host.content_sizing = cfg.sizing;
    rt.host.content_limits = (cfg.min_size, cfg.max_size);
    let mut core = OverlayCore::new(
        rt,
        shared_core.clone(),
        cfg.name,
        cfg.at,
        cfg.interactive,
        cfg.options,
        cfg.pointer_edge,
        cfg.on_created,
        cfg.macos_level,
        cfg.macos_color_space,
        cfg.window_backdrop,
        cfg.animate_reveal,
        cfg.suspend_during_file_dialog,
        cfg.release_after,
    );
    if cfg.on_frame_encoded.is_some() {
        core.frame_reports =
            crate::frame::encoded::FrameReports::new(cfg.on_frame_encoded, Some(cfg.name));
    }
    core.rest_after = cfg.rest_after;
    core.frame_latency = cfg.frame_latency;
    core.wide_color = cfg.wide_color;
    core.wide_color_blend = cfg.wide_color_blend;
    core.wide_color_depth = cfg.wide_color_depth;
    rt.set_wide_color_depth(cfg.wide_color_depth);
    core.vsync = cfg.vsync;
    core.present_mode = cfg.present_mode;
    core.retain_large_damage = cfg.retain_large_damage;
    core.layer_cache_budget = cfg.layer_cache_budget;
    core.keyboard_dispatch = cfg.keyboard_dispatch;
    core.pointer_dispatch = cfg.pointer_dispatch;
    core.on_materials = cfg.on_materials;
    core.requested_renderer = cfg.renderer;
    core.sizing = sizing::SizingConfig {
        mode: cfg.sizing,
        min_size: cfg.min_size,
        max_size: cfg.max_size,
    };
    core.wayland_layer = cfg.wayland_layer;
    core.sync_runtime_sizing(rt);
    core.prewarm_effects = defaults.prewarm_effects;
    core.prewarm_shaders = cfg
        .prewarm_shaders
        .unwrap_or_else(|| defaults.prewarm_shaders.clone());
    core.terminal_loss
        .set_latch(defaults.gpu_loss_latch.clone());
    core.outside_namespace = cfg.outside_namespace;
    core.outside_all_outputs = cfg.outside_all_outputs;
    core.outside_layer = cfg.outside_layer;
    core.outside_hole_frame = cfg.outside_hole_frame;
    core.wayland_surface = cfg.wayland_surface;
    core
}

#[doc(hidden)] pub fn build_parts<T: 'static>(
    spec: OverlaySpec<T>,
    state: T,
    defaults: &OverlayDefaults,
    shared: Arc<Shared<T>>,
) -> (OverlayCore, TypedOverlayApp<T>, InheritedOverlaySettings) {
    let OverlaySpec {
        name,
        size,
        edge,
        margin,
        align,
        inset,
        interactive,
        view,
        mut options,
        on_key,
        on_created,
        on_availability,
        poll,
        compositor,
        setup,
        mut runtime,
        font_smoothing,
        wheel_glide,
        wheel_curve,
        wheel_line,
        trackpad_scroll_multiplier,
        trackpad_momentum,
        in_window_popup_menus,
        macos_level,
        macos_color_space,
        window_backdrop,
        frame_latency,
        wide_color,
        wide_color_blend,
        wide_color_depth,
        vsync,
        present_mode,
        retain_large_damage,
        layer_cache_budget,
        keyboard_dispatch,
        pointer_dispatch,
        on_materials,
        animate_reveal,
        suspend_during_file_dialog,
        release_after,
        rest_after,
        renderer,
        pointer_edge,
        pointer_insets,
        sizing,
        min_size,
        max_size,
        outside_namespace,
        outside_all_outputs,
        outside_layer,
        outside_hole_frame,
        on_outside_press,
        on_outside_press_detail,
        on_placement,
        on_displays,
        on_active_space,
        on_frame_encoded,
        on_frame_drawn,
        wayland_layer,
        wayland_surface,
        prewarm_shaders,
        scenes,
    } = spec;
    options.pointer_insets = pointer_insets;
    let (inherited, text) = prepare_overlay_runtime(
        &mut runtime.core,
        OverlayRuntimeOverrides {
            font_smoothing,
            wheel_glide,
            wheel_curve,
            wheel_line,
            trackpad_scroll_multiplier,
            trackpad_momentum,
            in_window_popup_menus,
            has_prewarm_shaders: prewarm_shaders.is_some(),
        },
        defaults,
    );
    let mut rt = Runtime::with_text_hosted(state, view, size, Env::default(), text);
    rt.configure(runtime);
    configure_overlay_runtime_core(rt.core_mut(), name, compositor.is_some());
    rt.on_key = on_key;
    // App and overlay may use different state types. Downcast the function pointer
    // once, without a per-frame adapter or changing App::overlay's generic API.
    rt.poll = poll.or_else(|| {
        defaults
            .poll
            .as_deref()
            .and_then(|f| f.downcast_ref::<fn(&mut T, f64, &mut Tx) -> bool>())
            .copied()
    });
    rt.set_live_visible(false);
    let core = build_overlay_core(
        rt.core_mut(),
        &shared.core,
        defaults,
        OverlayCoreConfig {
            name,
            at: Placement { size, edge, margin, align, inset },
            interactive,
            options,
            on_created,
            macos_level,
            macos_color_space,
            window_backdrop,
            frame_latency,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            vsync,
            present_mode,
            retain_large_damage,
            layer_cache_budget,
            keyboard_dispatch,
            pointer_dispatch,
            on_materials,
            animate_reveal,
            suspend_during_file_dialog,
            release_after,
            rest_after,
            renderer,
            pointer_edge,
            sizing,
            min_size,
            max_size,
            outside_namespace,
            outside_all_outputs,
            outside_layer,
            outside_hole_frame,
            on_frame_encoded,
            wayland_layer,
            wayland_surface,
            prewarm_shaders,
        },
    );
    let after_hidden_slot = AfterHiddenSlot::new(shared.clone());
    let after_presented_slot = AfterPresentedSlot::new(shared.clone());
    let after_committed_slot = AfterCommittedSlot::new(shared.clone());
    let typed = TypedOverlayApp {
        rt,
        compositor,
        setup,
        on_availability,
        on_outside_press,
        on_outside_press_detail,
        on_placement,
        on_displays,
        on_active_space,
        on_frame_drawn,
        shared,
        after_hidden_slot,
        after_presented_slot,
        after_committed_slot,
        scenes,
    };
    (core, typed, inherited)
}

impl OverlayHost {
    #[doc(hidden)] pub fn new<S: 'static, T: 'static>(
        spec: OverlaySpec<T>,
        state: T,
        app: &AppSpec<S>,
        app_defaults: AppOverlayDefaults,
    ) -> (Self, OverlayHandle<T>) {
        crate::overlay::runtime_hooks::register_overlay();
        let defaults = OverlayDefaults::bare_from_spec(app, app_defaults);
        let (shared, handle) = OverlayHandle::<T>::pending();
        let host = Self::from_shared(spec, state, &defaults, shared);
        (host, handle)
    }

    #[doc(hidden)] pub fn from_shared<T: 'static>(
        spec: OverlaySpec<T>,
        state: T,
        defaults: &OverlayDefaults,
        shared: Arc<Shared<T>>,
    ) -> Self {
        crate::overlay::runtime_hooks::register_overlay();
        let (core, typed, inherited) = build_parts(spec, state, defaults, shared);
        OverlayHost {
            core,
            app: Box::new(typed),
            inherited,
            staged_requests: None,
        }
    }

    inherit_overlay_settings! {
        inherit_font_smoothing(font_smoothing: crate::FontSmoothing) => set_font_smoothing;
        inherit_wheel_glide(wheel_glide: bool) => set_wheel_glide;
        inherit_wheel_curve(wheel_curve: crate::WheelCurve) => set_wheel_curve;
        inherit_wheel_line(wheel_line: Option<f32>) => set_wheel_line;
        inherit_trackpad_scroll_multiplier(trackpad_scroll_multiplier: f32) => set_trackpad_scroll_multiplier;
        inherit_trackpad_momentum(trackpad_momentum: bool) => set_trackpad_momentum;
        inherit_in_window_popup_menus(in_window_popup_menus: bool) => set_in_window_popup_menus;
    }

    #[doc(hidden)] pub fn set_prewarm_effects(&mut self, effects: crate::PrewarmEffects) {
        self.core.prewarm_effects = effects;
    }

    #[doc(hidden)] pub fn inherit_prewarm_shaders(&mut self, specs: &[crate::ShaderSpec]) {
        if self.inherited.prewarm_shaders {
            self.core.prewarm_shaders.clear();
            self.core.prewarm_shaders.extend_from_slice(specs);
        }
    }

    #[doc(hidden)] pub fn set_gpu_loss_latch(
        &mut self,
        latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>,
    ) {
        self.core.terminal_loss.set_latch(latch);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn has_staged_show(&self) -> bool {
        matches!(
            self.staged_requests.as_ref().and_then(|r| r.visibility),
            Some(requests::Visibility::Show(_))
        )
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn prewarm_shaders(&self) -> &[crate::ShaderSpec] {
        &self.core.prewarm_shaders
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn drain_updates_for_test(&mut self) {
        let _ = self.app.drain_updates();
        self.core.take_window_requests(self.app.rt_mut());
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn attach_gpu_for_test(
        &mut self,
        gpu: Arc<crate::render::Gpu>,
        renderer: crate::render::Renderer,
    ) {
        self.core.gpu = Some(gpu);
        self.core.renderer = Some(renderer);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn renderer_for_test(&mut self) -> Option<&mut crate::render::Renderer> {
        self.core.renderer.as_mut()
    }
}
