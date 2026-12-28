//! Non-generic web startup, island-queueing, and quit/panic dispatch helpers shared across all
//! [`super::TypedWebApp`] and [`super::SharedWebApp`] instantiations.

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::Waker;
use crate::app::shell_hooks::{MenuGuard, ShortcutsGuard};
use crate::app::{IslandControl, IslandHandle, OnWindow, Shared, SharedCore};
use crate::frame::stage::{HostObservability, WindowObservability};
use crate::runtime::{AppDriver, RuntimeCore};

use super::super::islands::SharedIslandDefaults;
use super::{QueuedWebIsland, RawStartFn, StartedWebApp, WebApp};

pub(super) trait ErasedWebAppLauncherTrait {
    fn check(&mut self) -> Result<(), String>;
    fn pending_shared_island_targets(&self) -> Vec<String>;
    fn fail_pending_islands(&mut self, err: &str);
    fn into_start(
        self: Box<Self>,
        window_key: Option<String>,
        automation: bool,
        keep_awake: bool,
        inhibit_shortcuts: bool,
        #[cfg(debug_assertions)] restore_key: Option<String>,
    ) -> RawStartFn;
}

pub(super) struct StartMeta {
    pub(super) window_key: Option<String>,
    pub(super) automation: bool,
    pub(super) keep_awake: bool,
    pub(super) inhibit_shortcuts: bool,
    pub(super) prewarm_shaders: Vec<crate::ShaderSpec>,
    pub(super) families: (&'static str, &'static str),
    pub(super) srgb_blend: bool,
    pub(super) prewarm_effects: crate::PrewarmEffects,
    pub(super) prewarm_effects_explicit: bool,
    pub(super) cpu_first: crate::CpuFirst,
    pub(super) web_idle_surface_reconfigure: Option<std::time::Duration>,
    pub(super) whole_frames: bool,
    pub(super) test_id_attribute: Option<String>,
    #[cfg(debug_assertions)]
    pub(super) restore_key: Option<String>,
}

impl StartMeta {
    #[inline(never)]
    pub(super) fn into_island_defaults(
        self,
        fonts: &'static [&'static [u8]],
    ) -> SharedIslandDefaults {
        SharedIslandDefaults {
            fonts,
            families: self.families,
            srgb_blend: self.srgb_blend,
            test_id_attribute: self.test_id_attribute,
            web_automation: self.automation,
            keep_awake: self.keep_awake,
            inhibit_shortcuts: self.inhibit_shortcuts,
            cpu_first: self.cpu_first,
            web_idle_surface_reconfigure: self.web_idle_surface_reconfigure,
            whole_frames: self.whole_frames,
            prewarm_effects: rune_render::effect_warm::resolve_web_prewarm_effects(
                self.prewarm_effects,
                self.prewarm_effects_explicit,
            ),
        }
    }
}

pub(super) struct PreparedStart {
    pub(super) observability: HostObservability,
    #[cfg(debug_assertions)]
    pub(super) restored: Option<Vec<u8>>,
}

fn with_fonts(mut fonts: &'static [&'static [u8]], extra: Vec<Vec<u8>>) -> &'static [&'static [u8]] {
    for bytes in extra {
        fonts = crate::app::with_font(fonts, bytes);
    }
    fonts
}

#[inline(never)]
pub(super) fn begin_start(
    spec_fonts: &mut &'static [&'static [u8]],
    extra_fonts: Vec<Vec<u8>>,
    observability: WindowObservability,
    window_key: Option<&str>,
    #[cfg(debug_assertions)] restore_key: Option<&str>,
) -> PreparedStart {
    *spec_fonts = with_fonts(*spec_fonts, extra_fonts);
    let observability = crate::frame::stage::new_host_observability(observability, window_key);
    #[cfg(debug_assertions)]
    let restored = restore_key.and_then(crate::platform::target_hooks::web_take_dev_state);
    PreparedStart {
        observability,
        #[cfg(debug_assertions)]
        restored,
    }
}

#[inline(never)]
pub(super) fn configure_started_core(core: &mut RuntimeCore, meta: &StartMeta) {
    core.set_window_key(meta.window_key.as_deref());
    core.set_subtree_capture_hosted(true);
    core.host.keep_awake = meta.keep_awake;
    core.host.inhibit_shortcuts = meta.inhibit_shortcuts;
    core.host.web_automation = meta.automation;
}

#[inline(never)]
pub(super) fn finish_started_app(
    app: Box<dyn WebApp>,
    menus: MenuGuard,
    shortcuts: ShortcutsGuard,
    fonts: &'static [&'static [u8]],
    observability: HostObservability,
    prewarm_shaders: Vec<crate::ShaderSpec>,
) -> StartedWebApp {
    StartedWebApp { app, menus, shortcuts, fonts, observability, prewarm_shaders }
}

pub(super) struct IslandMeta {
    pub(super) canvas_id: String,
    pub(super) size: (f32, f32),
    pub(super) fit_height: bool,
    pub(super) transparent: bool,
    pub(super) click_through_empty: bool,
    pub(super) preserve_host_focus: bool,
    pub(super) web_idle_surface_reconfigure: Option<Option<std::time::Duration>>,
    pub(super) cpu_first: Option<crate::CpuFirst>,
    pub(super) on_ready: Option<OnWindow>,
    pub(super) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
}

pub(super) struct PreparedQueuedIsland {
    id: u64,
    canvas_id: String,
    size: (f32, f32),
    fit_height: bool,
    transparent: bool,
    srgb_blend: bool,
    prewarm_effects: crate::PrewarmEffects,
    click_through_empty: bool,
    preserve_host_focus: bool,
    keep_awake: bool,
    inhibit_shortcuts: bool,
    web_idle_surface_reconfigure: Option<std::time::Duration>,
    whole_frames: bool,
    cpu_first: crate::CpuFirst,
    on_ready: Option<OnWindow>,
    on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(super) shared: Arc<SharedCore>,
    control: Arc<IslandControl>,
}

impl PreparedQueuedIsland {
    #[inline(never)]
    pub(super) fn finish(self, start: RawStartFn) -> QueuedWebIsland {
        QueuedWebIsland {
            id: self.id,
            canvas_id: self.canvas_id,
            size: self.size,
            fit_height: self.fit_height,
            transparent: self.transparent,
            srgb_blend: self.srgb_blend,
            prewarm_effects: self.prewarm_effects,
            click_through_empty: self.click_through_empty,
            preserve_host_focus: self.preserve_host_focus,
            keep_awake: self.keep_awake,
            inhibit_shortcuts: self.inhibit_shortcuts,
            web_idle_surface_reconfigure: self.web_idle_surface_reconfigure,
            whole_frames: self.whole_frames,
            cpu_first: self.cpu_first,
            on_ready: self.on_ready,
            on_frame_encoded: self.on_frame_encoded,
            shared: self.shared,
            control: self.control,
            popup: None,
            start,
        }
    }
}

#[inline(never)]
pub(super) fn prepare_queued_island(
    meta: IslandMeta,
    defaults: &SharedIslandDefaults,
    handle: IslandHandle,
    shared: Arc<SharedCore>,
) -> PreparedQueuedIsland {
    let id = handle.inner.id();
    crate::app::web_island::rebind_direct_canvas_to_island(&meta.canvas_id, id);
    PreparedQueuedIsland {
        id,
        canvas_id: meta.canvas_id,
        size: meta.size,
        fit_height: meta.fit_height,
        transparent: meta.transparent,
        srgb_blend: defaults.srgb_blend,
        prewarm_effects: defaults.prewarm_effects,
        click_through_empty: meta.click_through_empty,
        preserve_host_focus: meta.preserve_host_focus,
        keep_awake: defaults.keep_awake,
        inhibit_shortcuts: defaults.inhibit_shortcuts,
        web_idle_surface_reconfigure: meta
            .web_idle_surface_reconfigure
            .unwrap_or(defaults.web_idle_surface_reconfigure),
        whole_frames: defaults.whole_frames,
        cpu_first: meta.cpu_first.unwrap_or(defaults.cpu_first),
        on_ready: meta.on_ready,
        on_frame_encoded: meta.on_frame_encoded,
        shared,
        control: handle.inner,
    }
}

#[inline(never)]
pub(super) fn finish_sibling_start(
    app: Box<dyn WebApp>,
    fonts: &'static [&'static [u8]],
    observability: HostObservability,
    wake: Waker,
) -> StartedWebApp {
    let dummy_shared = Arc::new(Shared::<()>::default());
    let menus = MenuGuard::attach(&dummy_shared, false);
    let shortcuts = ShortcutsGuard::attach(&dummy_shared, wake, false, false);
    StartedWebApp { app, menus, shortcuts, fonts, observability, prewarm_shaders: Vec::new() }
}

#[inline(never)]
pub(super) fn run_in_quit_scope(scope: crate::quit::ScopedQuit, f: &mut dyn FnMut()) {
    crate::quit::with_scoped_quit(scope, f);
}

#[inline(never)]
pub(super) fn try_invoke_on_panic(
    core: &mut RuntimeCore,
    driver: &mut dyn AppDriver,
    report: &crate::PanicReport,
) -> bool {
    if !driver.has_on_panic() {
        return false;
    }
    core.invoke_on_panic(driver, report);
    true
}
