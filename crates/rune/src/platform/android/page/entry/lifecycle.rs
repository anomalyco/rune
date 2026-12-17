//! Runtime initialization, host notifications, and shared-window requests for a page.

use super::{PageShellAction, PendingPage, StackEnv, TypedPage};
use crate::ColorScheme;
use crate::app::shared_runtime::{HostRuntime, shared_runtime_for_spec};
use crate::app::{WindowRequests, runtime_for_configured};
use crate::el::Shell;
#[cfg(target_os = "android")]
use crate::frame::clock::FrameClock;
#[cfg(target_os = "android")]
use crate::platform::android::surface::AndroidSurface;
#[cfg(target_os = "android")]
use crate::platform::embed::EmbedFrame;
use crate::runtime::{Env, Waker};

#[inline]
fn effective_dark(scheme: ColorScheme, system_dark: bool) -> bool {
    match scheme {
        ColorScheme::System => system_dark,
        ColorScheme::Dark => true,
        ColorScheme::Light => false,
    }
}

impl<S: 'static> Drop for TypedPage<S> {
    fn drop(&mut self) {
        self.notify_released();
    }
}

impl<S: 'static> TypedPage<S> {
    fn notify_released(&mut self) {
        if self.announced {
            self.announced = false;
            if let Some(on_released) = self.on_window_released.as_mut() {
                on_released(&self.handle);
            }
        }
    }

    pub(in super::super) fn notify_ready_after_draw(&mut self) {
        if !self.ready_notified {
            self.ready_notified = true;
            self.handle.set_ready(true);
            if let Some(on_ready) = self.on_ready.as_mut() {
                on_ready(&self.handle);
            }
        }
    }

    pub(in super::super) fn has_back_gesture_handler_inner(&self) -> bool {
        if let Some(rt) = &self.rt {
            return rt.core().has_back_gesture_handler(rt.has_on_back_gesture());
        }
        match &self.pending {
            Some(
                PendingPage::Owned { runtime_config, .. }
                | PendingPage::PrimaryShared { runtime_config, .. },
            ) => runtime_config.on_back_gesture.is_some(),
            Some(PendingPage::SharedSecondary { spec, .. }) => spec.on_back_gesture.is_some(),
            None => false,
        }
    }

    pub(in super::super) fn connect_shared_inner(&mut self, wake: Waker) {
        #[cfg(target_os = "android")]
        {
            self.clipboard.connect(wake.clone());
            self.frame_capture.connect(wake.clone());
        }
        self.shared_waker = wake.clone();
        if let Some(rt) = &mut self.rt {
            rt.update_peer_waker(wake.clone());
        }
        self.shared.connect(wake);
    }

    pub(in super::super) fn save_state_inner(&mut self) -> crate::app::saved_state::SaveOutcome {
        if let Some(rt) = &mut self.rt {
            let hooks = &mut self.saved_state;
            return rt.with_scoped_state_ref(|s| hooks.save(s));
        }
        match &self.pending {
            Some(PendingPage::Owned { state, .. }) => self.saved_state.save(state),
            Some(PendingPage::PrimaryShared { shared_state, .. }) => {
                let state = shared_state.borrow();
                self.saved_state.save(&state)
            }
            Some(PendingPage::SharedSecondary { .. }) | None => {
                crate::app::saved_state::SaveOutcome::Empty
            }
        }
    }

    pub(in super::super) fn apply_saved_state_inner(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty()
            || bytes.len() > crate::app::MAX_SAVED_STATE_BYTES
            || self.saved_state_delivered
        {
            return false;
        }
        if let Some(pending) = &mut self.pending {
            let applied = match pending {
                PendingPage::Owned { state, .. } => self.saved_state.restore(state, bytes),
                PendingPage::PrimaryShared { shared_state, .. } => {
                    let mut state = shared_state.borrow_mut();
                    self.saved_state.restore(&mut state, bytes)
                }
                PendingPage::SharedSecondary { .. } => false,
            };
            if applied {
                let discarded = self.saved_state.take_initial();
                drop(discarded);
                self.saved_state_delivered = true;
            }
            return applied;
        }
        if let Some(rt) = &mut self.rt {
            if !self.saved_state.has_restore() {
                return false;
            }
            let hooks = &mut self.saved_state;
            let mut applied = false;
            rt.update(|state, _| {
                applied = hooks.restore(state, bytes);
            });
            if applied {
                let discarded = self.saved_state.take_initial();
                drop(discarded);
                self.saved_state_delivered = true;
            }
            return applied;
        }
        false
    }

    pub(in super::super) fn deliver_initial_saved_state_inner(&mut self) -> bool {
        if self.saved_state_delivered {
            return false;
        }
        let Some(bytes) = self.saved_state.take_initial() else {
            return false;
        };
        self.apply_saved_state_inner(&bytes)
    }

    pub(in super::super) fn clear_staged_initial_saved_state_inner(&mut self) {
        self.saved_state.clear_staged_initial();
    }

    pub(in super::super) fn ensure_runtime_inner(&mut self, env: StackEnv, wake: &Waker) {
        if self.rt.is_some() {
            return;
        }
        if !self.saved_state_delivered {
            let _ = self.deliver_initial_saved_state_inner();
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        let _startup = self.observability.scope_stages(None);
        let dark = effective_dark(self.color_scheme, env.dark);
        let mut rt = match pending {
            PendingPage::Owned {
                spec,
                state,
                runtime_config,
            } => HostRuntime::Owned(runtime_for_configured(
                &spec,
                state,
                env.viewport,
                Env::new(dark, env.scale),
                wake.clone(),
                Some(runtime_config),
            )),
            PendingPage::PrimaryShared {
                spec,
                shared_state,
                runtime_config,
            } => {
                let state = Box::new(shared_state.take_state_for_init());
                let owned = runtime_for_configured(
                    &spec,
                    state,
                    env.viewport,
                    Env::new(dark, env.scale),
                    wake.clone(),
                    Some(runtime_config),
                );
                let defaults = self.shared_defaults.clone().unwrap_or_default();
                HostRuntime::from_owned_with_shared(owned, shared_state, wake.clone(), defaults)
            }
            PendingPage::SharedSecondary { spec, shared_state } => {
                HostRuntime::Shared(shared_runtime_for_spec(
                    &spec,
                    shared_state,
                    env.viewport,
                    Env::new(dark, env.scale),
                    wake.clone(),
                    None,
                    true,
                ))
            }
        };
        let core = rt.core_mut();
        core.set_window_key(Some(&self.key));
        core.transparent = self.transparent;
        core.host.set_color_scheme(self.color_scheme);
        self.env_touch_controls = env.touch_controls;
        core.set_touch_controls(env.touch_controls);
        core.set_os_drag(false);
        core.set_pointer_lock_supported(false);
        #[cfg(target_os = "android")]
        {
            core.host.open_urls_natively = true;
            core.host.file_dialogs = true;
            core.host.user_presence_host = true;
            core.host.text_menus = true;
        }
        let now = crate::time::now();
        core.wall_start = Some(now);
        core.frame.set_record_events(false);
        core.set_safe_area(env.safe_area);
        core.set_keyboard_inset(env.keyboard_inset);
        core.set_display_features(env.display_features.as_deref().unwrap_or(&[]).iter().copied());
        if let Some(secs) = env.touch_long_press {
            core.set_touch_long_press(secs);
        }
        core.set_system_accent(env.accent);
        core.set_system_reduced_transparency(env.reduced_transparency);
        core.set_system_reduced_motion(env.reduced_motion);
        core.set_system_increased_contrast(env.increased_contrast);
        core.set_system_text_scale(env.text_scale);
        if let Some(langs) = env.languages.as_deref() {
            core.sync_os_languages_with(|| langs.to_vec());
        }
        if let Some(cycle) = env.hour_cycle {
            core.sync_os_hour_cycle(cycle);
        }
        if self.compositor.is_some() {
            core.track_marks = true;
        } core.host.inhibit_shortcuts = self.inhibit_shortcuts; if self.inhibit_shortcuts { let _ = core.sync_shortcuts_inhibit_status(crate::ShortcutsInhibitStatus::Unsupported); }
        if let Some(status) = env.network_status {
            rt.with_driver(&mut |core, app| {
                _ = core.set_network_status(app, status);
            });
        }
        #[cfg(target_os = "android")]
        {
            self.clock = Some(FrameClock::new(now));
        }
        self.rt = Some(rt);
    }

    pub(in super::super) fn sync_env_inner(&mut self, env: StackEnv) {
        let dark = effective_dark(self.color_scheme, env.dark);
        if let Some(rt) = &mut self.rt {
            let core = rt.core_mut();
            #[cfg(target_os = "android")]
            if core.env.scale.to_bits() != env.scale.to_bits() {
                self.damage.reset();
            }
            core.set_viewport(env.viewport, env.scale);
            core.set_system_dark(dark);
            core.set_safe_area(env.safe_area);
            core.set_keyboard_inset(env.keyboard_inset);
            core.set_display_features(env.display_features.as_deref().unwrap_or(&[]).iter().copied());
            if self.env_touch_controls != env.touch_controls {
                self.env_touch_controls = env.touch_controls;
                core.set_touch_controls(env.touch_controls);
            }
            core.set_touch_long_press(env.touch_long_press.unwrap_or(0.0));
            core.set_system_accent(env.accent);
            core.set_system_reduced_transparency(env.reduced_transparency);
            core.set_system_reduced_motion(env.reduced_motion);
            core.set_system_increased_contrast(env.increased_contrast);
            core.set_system_text_scale(env.text_scale);
            if let Some(langs) = env.languages.as_deref() {
                core.sync_os_languages_with(|| langs.to_vec());
            }
            if let Some(cycle) = env.hour_cycle {
                core.sync_os_hour_cycle(cycle);
            }
            if let Some(status) = env.network_status {
                rt.with_driver(&mut |core, app| {
                    _ = core.set_network_status(app, status);
                });
            }
        }
        self.handle.set_non_winit_scale(Some(f64::from(env.scale)));
    }

    pub(in super::super) fn set_color_scheme_inner(&mut self, scheme: ColorScheme, system_dark: bool) {
        self.color_scheme = scheme;
        let dark = effective_dark(scheme, system_dark);
        if let Some(rt) = &mut self.rt {
            rt.core_mut().host.set_color_scheme(scheme);
            rt.core_mut().set_system_dark(dark);
        }
    }

    #[cfg(target_os = "android")]
    pub(in super::super) fn srgb_blend_inner(&self) -> bool {
        self.rt.as_ref().map_or_else(
            || match self.pending.as_ref() {
                Some(
                    PendingPage::Owned { runtime_config, .. }
                    | PendingPage::PrimaryShared { runtime_config, .. },
                ) => runtime_config.srgb_blend,
                Some(PendingPage::SharedSecondary { spec, shared_state }) => spec
                    .srgb_blend
                    .unwrap_or_else(|| {
                        shared_state
                            .defaults_clone::<crate::app::shared_runtime::SharedWindowDefaults>()
                            .srgb_blend
                    }),
                None => true,
            },
            |rt| rt.core().srgb_blend(),
        )
    }

    pub(in super::super) fn announce_created_inner(&mut self) {
        if self.announced {
            return;
        }
        self.announced = true;
        if let Some(created) = self.on_created.take() {
            created(self.handle.clone());
        }
        if let Some(on_window) = self.on_window.as_mut() {
            on_window(&self.handle);
        }
    }

    #[cfg(target_os = "android")]
    fn release_hidden_damage(&mut self) {
        self.damage.reset();
        if let Some(renderer) = &mut self.renderer {
            renderer.release_damage_retained();
        }
    }

    /// Releases retained damage and parked offscreen spare targets when the Android activity moves
    /// to the background (`Event::Stopped` -> `Effect::SetVisible(false)`) so mobile `16 MiB`
    /// spare layer pools never linger while backgrounded.
    #[cfg(target_os = "android")]
    fn release_background_resources(&mut self) {
        self.damage.reset();
        if let Some(renderer) = &mut self.renderer {
            renderer.release_damage_retained();
            if let Some(rt) = &mut self.rt {
                let core = rt.core_mut();
                renderer.core.sync_outline_used_rows(core.text.atlas.outlines.rows());
                let _ = renderer.give_back(
                    false,
                    &mut core.text.atlas.resident_caches,
                    &core.images,
                );
            } else {
                renderer.trim_spare_to_warm();
            }
        }
    }

    pub(in super::super) fn set_active_inner(
        &mut self,
        active: bool,
        host_visible: bool,
        host_focused: bool,
        env: StackEnv,
        wake: &Waker,
    ) {
        let visible = active && host_visible;
        let focused = active && host_focused;
        #[cfg(target_os = "android")]
        if !visible {
            self.release_hidden_damage();
        }
        self.shared.set_visible(visible);
        if active {
            self.ensure_runtime_inner(env.clone(), wake);
            self.sync_env_inner(env);
            let mut focus_changed = None;
            if let Some(rt) = &mut self.rt {
                let page_focused = &mut self.focused;
                rt.with_driver(&mut |core, app| {
                    core.set_live_visible(app, visible);
                    if focused != *page_focused {
                        *page_focused = focused;
                        focus_changed = Some(focused);
                        core.window_focus(app, focused);
                    }
                });
                #[cfg(target_os = "android")]
                {
                    rt.core_mut().edit.ime_reset = true;
                }
                rt.core_mut().invalidate();
            }
            if let Some(f) = focus_changed {
                self.observability.report_focus(f);
            }
        } else {
            self.handle.set_non_winit_scale(None);
            let mut lost_focus = false;
            if let Some(rt) = &mut self.rt {
                #[cfg(target_os = "android")]
                rt.core_mut().finish_composition();
                let page_focused = &mut self.focused;
                rt.with_driver(&mut |core, app| {
                    if *page_focused {
                        *page_focused = false;
                        lost_focus = true;
                        core.window_focus(app, false);
                    }
                    core.set_live_visible(app, false);
                });
            }
            if lost_focus {
                self.observability.report_focus(false);
            }
            #[cfg(target_os = "android")]
            self.ime_window.clear();
        }
    }

    pub(in super::super) fn set_host_visible_inner(&mut self, visible: bool) {
        #[cfg(target_os = "android")]
        if !visible {
            self.release_background_resources();
        }
        self.shared.set_visible(visible);
        if let Some(rt) = &mut self.rt {
            rt.with_driver(&mut |core, app| {
                core.set_live_visible(app, visible);
            });
        }
    }

    pub(in super::super) fn set_host_focused_inner(&mut self, focused: bool) {
        if self.focused == focused {
            return;
        }
        if let Some(rt) = &mut self.rt {
            self.focused = focused;
            self.observability.report_focus(focused);
            rt.with_driver(&mut |core, app| {
                core.window_focus(app, focused);
            });
        }
    }

    pub(in super::super) fn mark_closed_inner(&mut self) {
        #[cfg(target_os = "android")]
        self.release_hidden_damage();
        self.notify_released();
        self.ready_notified = false;
        self.handle.set_ready(false);
        self.handle.set_non_winit_scale(None);
        self.shared.set_visible(false);
        let mut lost_focus = false;
        if let Some(rt) = &mut self.rt {
            let page_focused = &mut self.focused;
            rt.with_driver(&mut |core, app| {
                if *page_focused {
                    *page_focused = false;
                    lost_focus = true;
                    core.window_focus(app, false);
                }
                core.set_live_visible(app, false);
            });
        }
        if lost_focus {
            self.observability.report_focus(false);
        }
    }

    pub(in super::super) fn drain_shared_inner(&mut self, env: StackEnv, wake: &Waker) -> WindowRequests {
        if self.rt.is_none() && !self.shared.has_updates() {
            return self.shared.core.take_window();
        }
        self.ensure_runtime_inner(env, wake);
        let Some(rt) = &mut self.rt else {
            return self.shared.core.take_window();
        };
        #[cfg(target_os = "android")]
        let _ = self.clipboard.receive_core(rt.core_mut());
        let mut updated = false;
        let mut batch = self.shared.drain_window_with_share(rt, self.on_share.as_ref(), |changed| updated |= changed);
        batch.woken |= updated;
        rt.sync_shared_revision();
        #[cfg(target_os = "android")]
        self.clipboard.flush_core(rt.core_mut());
        batch
    }

    pub(in super::super) fn has_pending_shared_windows_inner(&self) -> bool {
        self.rt
            .as_ref()
            .is_some_and(|rt| !rt.core().host.pending_shared_windows.is_empty())
            || self.shared.has_shared_windows()
    }

    pub(in super::super) fn take_pending_shared_windows_inner(&mut self) -> Vec<crate::AnyWindowSpec> {
        let Some(rt) = &mut self.rt else {
            return Vec::new();
        };
        let from_handle = self.shared.take_shared_windows();
        let waker = self.shared_waker.clone();
        rt.take_pending_shared_windows(waker, self.shared_defaults.as_ref(), from_handle)
    }

    pub(in super::super) fn trim_memory_inner(
        &mut self,
        #[cfg(target_os = "android")] gpu: Option<&crate::render::Gpu>,
        action: crate::platform::android::memory::TrimMemoryAction,
    ) -> bool {
        let Some(rt) = &mut self.rt else {
            return false;
        };
        let all = action.release_all();
        {
            let core = rt.core_mut();
            match action {
                crate::platform::android::memory::TrimMemoryAction::Soft => {
                    core.trim_unused();
                    #[cfg(target_os = "android")]
                    if let Some(renderer) = &mut self.renderer {
                        renderer.core.sync_outline_used_rows(core.text.atlas.outlines.rows());
                        renderer.trim_unused(&mut core.text.atlas.resident_caches, &core.images);
                    }
                }
                crate::platform::android::memory::TrimMemoryAction::Rest
                | crate::platform::android::memory::TrimMemoryAction::UiHidden
                | crate::platform::android::memory::TrimMemoryAction::Pressure => {
                    if all {
                        core.drop_images();
                        if !core.live_visible() {
                            core.drop_hidden_masks();
                        }
                    }
                    core.rest();
                    #[cfg(target_os = "android")]
                    if let Some(renderer) = &mut self.renderer {
                        renderer.core.sync_outline_used_rows(core.text.atlas.outlines.rows());
                        let released_damage = renderer.give_back(
                            all,
                            &mut core.text.atlas.resident_caches,
                            &core.images,
                        );
                        if all {
                            self.damage.reset();
                            if let Some(gpu) = gpu
                                && !gpu.is_lost()
                            {
                                rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
                            }
                            renderer.trim_uploads();
                        } else if released_damage
                            && let Some(gpu) = gpu
                            && !gpu.is_lost()
                        {
                            rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
                        }
                    } else if all {
                        self.damage.reset();
                    }
                }
            }
        }
        let mut stale = false;
        let mut invoked_hook = false;
        if action.invoke_on_rest()
            && let Some(on_rest) = self.on_rest
        {
            invoked_hook = true;
            stale |= rt.update_if(on_rest);
        }
        if action.invoke_memory_warning()
            && let Some(on_memory_warning) = self.on_memory_warning
        {
            invoked_hook = true;
            stale |= rt.update_if(on_memory_warning);
        }
        if invoked_hook {
            #[cfg(target_os = "android")]
            self.clipboard.flush_core(rt.core_mut());
            #[cfg(not(target_os = "android"))]
            crate::clipboard::flush_memory(rt.core_mut());
        }
        stale || rt.core().stale()
    }

    pub(in super::super) fn run_on_quit_inner(&mut self, env: StackEnv, wake: &Waker) {
        let Some(f) = self.on_quit.take() else {
            return;
        };
        self.ensure_runtime_inner(env, wake);
        if let Some(rt) = &mut self.rt {
            rt.update(f);
            #[cfg(target_os = "android")]
            self.clipboard.flush_core(rt.core_mut());
            #[cfg(not(target_os = "android"))]
            crate::clipboard::flush_memory(rt.core_mut());
        }
    }

    #[cfg(target_os = "android")]
    pub(in super::super) fn notify_clock_change_inner(&mut self, kind: crate::ClockChangeKind) {
        if let Some(rt) = &mut self.rt {
            rt.with_driver(&mut |core, app| {
                core.notify_clock_change_with_driver(app, kind);
            });
        }
    }

    pub(in super::super) fn take_shell_action_inner(&mut self) -> PageShellAction {
        self.sync_tx_inhibit_shortcuts_inner(); let Some(rt) = &mut self.rt else {
            return PageShellAction::None;
        };
        let core = rt.core_mut();
        let shell = core.shell_request.take();
        let user_close = std::mem::take(&mut core.host.user_close_request);
        match shell {
            Some(Shell::Close) => PageShellAction::Close,
            _ if user_close => PageShellAction::UserCloseRequest,
            _ => PageShellAction::None,
        }
    }

    #[cfg(target_os = "android")]
    pub(in super::super) fn drop_renderer_inner(&mut self) {
        if let Some(c) = self.compositor.as_mut() {
            c.release_gpu();
        }
        self.renderer = None;
        self.damage.reset();
        self.renderer_generation = 0;
        self.renderer_gpu_generation = 0;
        if let Some(t) = self.gpu_telemetry.as_deref_mut() {
            t.invalidate_gpu_meta();
            t.clear_pending();
        }
        if let Some(rt) = self.rt.as_mut() {
            let core = rt.core_mut();
            core.invalidate_text_atlas();
            core.images.invalidate();
            core.set_gpu_adapter_info(None);
            let _ = core.reset_shader_statuses();
        }
    }

    #[cfg(target_os = "android")]
    pub(in super::super) fn draw_inner(
        &mut self,
        surface: &mut AndroidSurface,
        env: StackEnv,
        wake: &Waker,
        target: Option<crate::time::Instant>,
        refresh_hz: Option<f64>,
    ) -> Result<EmbedFrame, String> {
        self.ensure_runtime_inner(env, wake);
        let Some(rt) = &mut self.rt else {
            return Ok(EmbedFrame::default());
        };
        let effective_transparent =
            surface.sync_transparent(self.transparent, rt.core().srgb_blend());
        rt.core_mut().transparent = effective_transparent;
        let clock = self
            .clock
            .get_or_insert_with(|| FrameClock::new(crate::time::now()));
        let generation = surface.generation();
        let gpu_generation = surface.gpu_generation();
        if self.renderer.is_none() || self.renderer_gpu_generation != gpu_generation {
            if self.renderer.is_some() {
                if let Some(c) = self.compositor.as_mut() {
                    c.release_gpu();
                }
                self.renderer = None;
                let core = rt.core_mut();
                core.invalidate_text_atlas();
                core.images.invalidate();
                core.set_gpu_adapter_info(None);
                let _ = core.reset_shader_statuses();
            }
            let renderer = surface.new_renderer(
                rt.core_mut(),
                self.prewarm_effects,
                self.prewarm_effects_explicit,
                &self.prewarm_shaders,
            )?;
            self.renderer = Some(renderer);
            self.damage.reset();
            self.renderer_generation = generation;
            self.renderer_gpu_generation = gpu_generation;
            if let Some(t) = self.gpu_telemetry.as_deref_mut() {
                t.invalidate_gpu_meta();
                t.clear_pending();
            }
        } else if self.renderer_generation != generation {
            if let Some(renderer) = &mut self.renderer {
                surface.sync_renderer(renderer, rt.core_mut());
            }
            self.damage.reset();
            self.renderer_generation = generation;
            if let Some(t) = self.gpu_telemetry.as_deref_mut() {
                t.invalidate_gpu_meta();
            }
        }
        _ = self.clipboard.receive_core(rt.core_mut());
        _ = self.frame_capture.receive_core(rt.core_mut());
        let renderer = self.renderer.as_mut().expect("renderer initialized above");
        let damage = &mut self.damage;
        let capture_sink = self.frame_capture.sink();
        let compositor = &mut self.compositor;
        let frame_reports = &mut self.frame_reports;
        let observability = &self.observability;
        let on_frame_drawn = &mut self.on_frame_drawn;
        let gpu_telemetry = &mut self.gpu_telemetry;
        let outcome = rt.with_runtime_mut(|rt| {
            surface.draw_page(
                renderer,
                damage,
                clock,
                compositor,
                rt,
                target,
                refresh_hz,
                capture_sink,
                frame_reports,
                observability,
                on_frame_drawn,
                gpu_telemetry,
            )
        });
        surface.apply_prewarm_shaders(renderer, rt.core_mut(), Some(&mut self.prewarm_shaders));
        if renderer.prewarm_shaders() != self.prewarm_shaders.as_slice() {
            self.prewarm_shaders = renderer.prewarm_shaders().to_vec();
        }
        self.clipboard.flush_core(rt.core_mut());
        if outcome.drew {
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
            self.presented_frames.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.notify_ready_after_draw();
        }
        Ok(outcome)
    }

    #[cfg(target_os = "android")]
    pub(in super::super) fn receive_frame_captures_inner(&mut self) -> bool {
        self.rt
            .as_mut()
            .is_some_and(|rt| self.frame_capture.receive_core(rt.core_mut()))
    }

    pub(in super::super) fn cancel_frame_captures_inner(&mut self, error: crate::CaptureError) {
        if let Some(rt) = &mut self.rt {
            rt.with_driver(&mut |core, app| {
                core.cancel_frame_captures(app, error.clone());
            });
        }
    }

    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    pub(in super::super) fn inspect_with_driver_inner(
        &mut self,
        env: StackEnv,
        wake: &Waker,
        f: &mut dyn FnMut(&mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver),
    ) {
        self.ensure_runtime_inner(env, wake);
        if let Some(rt) = &mut self.rt {
            rt.with_driver(f);
            #[cfg(target_os = "android")]
            self.clipboard.flush_core(rt.core_mut());
            #[cfg(not(target_os = "android"))]
            crate::clipboard::flush_memory(rt.core_mut());
        }
    }

    #[cfg(test)]
    pub(in super::super) fn step_headless_frame_inner(
        &mut self,
        dt: f64,
        env: StackEnv,
        wake: &Waker,
        target: Option<crate::time::Instant>,
        refresh_hz: Option<f64>,
    ) -> bool {
        self.ensure_runtime_inner(env, wake);
        let Some(rt) = &mut self.rt else { return false };
        let mut frame_scope = self.observability.enter_frame(&mut self.frame_reports);
        let saved_attempt = frame_scope.saved_attempt();
        self.frame_reports.set_refresh(refresh_hz);
        self.frame_reports.latch_input();
        let started = crate::time::now();
        let mut animating = false;
        {
            let _runtime = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Runtime);
            rt.with_driver(&mut |core, app| { animating = core.frame(app, dt); });
        }
        let update_ms = started.elapsed().as_secs_f64() * 1000.0;
        let encoded = self.frame_reports.stamp();
        let present_returned = self.frame_reports.stamp();
        frame_scope.end();
        self.frame_reports.set_cache_counts(rt.core().cache_counts());
        let _seq = self.frame_reports.drawn_with_present(
            encoded,
            present_returned,
            target,
            started,
            update_ms,
            false,
        );
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            rt.with_runtime_mut(|rt| hook(rt));
        }
        self.frame_reports.end_attempt(saved_attempt);
        self.presented_frames.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.notify_ready_after_draw();
        animating
    }
}
