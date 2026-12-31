//! Runtime initialization, host notifications, and shared-window requests for a page.

use super::{PageShellAction, StackEnv, TypedPage};
use crate::ColorScheme;
use crate::app::WindowRequests;
use crate::el::Shell;
#[cfg(target_os = "android")]
use crate::frame::clock::FrameClock;
#[cfg(target_os = "android")]
use crate::platform::android::surface::{AndroidSurface, ChoreographerTarget};
#[cfg(target_os = "android")]
use crate::platform::embed::EmbedFrame;
use crate::runtime::{Env, Waker};

impl Drop for TypedPage {
    fn drop(&mut self) {
        #[cfg(target_os = "android")]
        if !std::thread::panicking()
            && let Some(t) = self.gpu_telemetry.as_deref_mut()
        {
            t.flush_discarded_touch_presents();
        }
        self.notify_released();
    }
}

impl TypedPage {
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
        self.state.has_back_gesture_handler()
    }

    pub(in super::super) fn connect_shared_inner(&mut self, wake: Waker) {
        #[cfg(target_os = "android")]
        {
            self.clipboard.connect(wake.clone());
            self.frame_capture.connect(wake.clone());
        }
        self.shared_waker = wake.clone();
        self.state.connect_shared(wake);
    }

    pub(in super::super) fn save_state_inner(&mut self) -> crate::app::saved_state::SaveOutcome {
        self.state.save_state()
    }

    pub(in super::super) fn apply_saved_state_inner(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty()
            || bytes.len() > crate::app::MAX_SAVED_STATE_BYTES
            || self.saved_state_delivered
        {
            return false;
        }
        let applied = self.state.restore_state(bytes);
        if applied {
            self.saved_state_delivered = true;
        }
        applied
    }

    pub(in super::super) fn deliver_initial_saved_state_inner(&mut self) -> bool {
        if self.saved_state_delivered {
            return false;
        }
        let Some(bytes) = self.state.take_initial_saved_state() else {
            return false;
        };
        self.apply_saved_state_inner(&bytes)
    }

    pub(in super::super) fn clear_staged_initial_saved_state_inner(&mut self) {
        self.state.clear_staged_initial_saved_state();
    }

    pub(in super::super) fn ensure_runtime_inner(&mut self, env: StackEnv, wake: &Waker) {
        if self.state.is_started() {
            return;
        }
        if !self.saved_state_delivered {
            let _ = self.deliver_initial_saved_state_inner();
        }
        if !self.state.has_pending() {
            return;
        }
        let _startup = self.observability.scope_stages(None);
        let dark = self
            .color_scheme
            .effective_dark(env.app_color_scheme, env.dark);
        if !self.state.start_runtime(
            env.viewport,
            Env::new(dark, env.scale),
            wake.clone(),
            self.shared_defaults.as_ref(),
        ) {
            return;
        }
        let has_compositor = self.state.has_compositor();
        let Some(core) = self.state.core_mut() else {
            return;
        };
        core.set_window_key(Some(&self.key));
        core.transparent = self.transparent;
        core.host.set_color_scheme(self.color_scheme);
        self.env_touch_controls = env.touch_controls;
        core.set_touch_controls(env.touch_controls);
        core.set_os_drag(false);
        core.set_pointer_lock_policy(if env.pointer_lock_supported {
            crate::runtime::LockPolicy::Async
        } else {
            crate::runtime::LockPolicy::Unsupported
        });
        #[cfg(target_os = "android")]
        {
            core.host.open_urls_natively = true;
            core.host.file_dialogs = true;
            core.host.user_presence_host = true;
            core.host.payment_host = cfg!(feature = "pay");
            core.host.text_menus = true;
        }
        #[cfg(any(target_os = "android", test))]
        {
            core.host.share_sheets = true;
            core.host.auth_session_host = true;
        }
        let now = crate::time::now();
        core.wall_start = Some(now);
        core.frame.set_record_events(false);
        core.set_safe_area(env.safe_area);
        env.apply_keyboard(core, false);
        core.set_display_features(env.display_features.as_deref().unwrap_or(&[]).iter().copied());
        if let Some(secs) = env.touch_long_press {
            core.set_touch_long_press(secs);
        }
        core.set_system_accent(env.accent);
        core.set_system_reduced_transparency(env.reduced_transparency);
        core.set_system_reduced_motion(env.reduced_motion);
        core.set_system_increased_contrast(env.increased_contrast);
        core.set_system_screen_reader(env.screen_reader);
        core.set_system_text_scale(env.text_scale);
        if let Some(langs) = env.languages.as_deref() {
            core.sync_os_languages_with(|| langs.to_vec());
        }
        if let Some(cycle) = env.hour_cycle {
            core.sync_os_hour_cycle(cycle);
        }
        if has_compositor {
            core.track_marks = true;
        } core.host.inhibit_shortcuts = self.inhibit_shortcuts; if self.inhibit_shortcuts { let _ = core.sync_shortcuts_inhibit_status(crate::ShortcutsInhibitStatus::Unsupported); }
        if let Some(status) = env.network_status {
            self.state.with_driver(&mut |core, app| {
                _ = core.set_network_status(app, status);
            });
        }
        #[cfg(target_os = "android")]
        {
            self.clock = Some(FrameClock::new(now));
        }
    }

    pub(in super::super) fn sync_env_inner(&mut self, env: StackEnv) {
        let dark = self
            .color_scheme
            .effective_dark(env.app_color_scheme, env.dark);
        if let Some(core) = self.state.core_mut() {
            #[cfg(target_os = "android")]
            if core.env.scale.to_bits() != env.scale.to_bits() {
                self.damage.reset();
            }
            core.set_viewport(env.viewport, env.scale);
            core.set_system_dark(dark);
            core.set_safe_area(env.safe_area);
            env.apply_keyboard(core, true);
            core.set_display_features(env.display_features.as_deref().unwrap_or(&[]).iter().copied());
            if self.env_touch_controls != env.touch_controls {
                self.env_touch_controls = env.touch_controls;
                core.set_touch_controls(env.touch_controls);
            }
            core.set_touch_long_press(env.touch_long_press.unwrap_or(0.0));
            core.set_pointer_lock_policy(if env.pointer_lock_supported {
                crate::runtime::LockPolicy::Async
            } else {
                crate::runtime::LockPolicy::Unsupported
            });
            core.set_system_accent(env.accent);
            core.set_system_reduced_transparency(env.reduced_transparency);
            core.set_system_reduced_motion(env.reduced_motion);
            core.set_system_increased_contrast(env.increased_contrast);
            core.set_system_screen_reader(env.screen_reader);
            core.set_system_text_scale(env.text_scale);
            if let Some(langs) = env.languages.as_deref() {
                core.sync_os_languages_with(|| langs.to_vec());
            }
            if let Some(cycle) = env.hour_cycle {
                core.sync_os_hour_cycle(cycle);
            }
            if let Some(status) = env.network_status {
                self.state.with_driver(&mut |core, app| {
                    _ = core.set_network_status(app, status);
                });
            }
        }
        self.handle.set_non_winit_scale(Some(f64::from(env.scale)));
    }

    pub(in super::super) fn color_scheme_inner(&self) -> ColorScheme {
        self.color_scheme
    }

    pub(in super::super) fn take_tx_color_scheme_inner(&mut self) -> Option<ColorScheme> {
        self.state.core_mut().and_then(|core| core.host.window_color_scheme.take())
    }

    pub(in super::super) fn set_color_scheme_inner(&mut self, scheme: ColorScheme, system_dark: bool) {
        self.color_scheme = scheme;
        let dark = scheme.is_dark(system_dark);
        if let Some(core) = self.state.core_mut() {
            let _ = core.host.window_color_scheme.take();
            core.host.set_color_scheme(scheme);
            core.set_system_dark(dark);
        }
    }

    #[cfg(target_os = "android")]
    pub(in super::super) fn srgb_blend_inner(&self) -> bool {
        self.state.srgb_blend()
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
            if let Some(core) = self.state.core_mut() {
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
        if !visible {
            self.clear_unlatched_touch();
            #[cfg(target_os = "android")]
            self.release_hidden_damage();
        }
        self.state.set_shared_visible(visible);
        if active {
            self.ensure_runtime_inner(env.clone(), wake);
            self.sync_env_inner(env);
            let mut focus_changed = None;
            if self.state.is_started() {
                let page_focused = &mut self.focused;
                self.state.with_driver(&mut |core, app| {
                    core.set_live_visible(app, visible);
                    if focused != *page_focused {
                        *page_focused = focused;
                        focus_changed = Some(focused);
                        core.window_focus(app, focused);
                    }
                });
                if let Some(core) = self.state.core_mut() {
                    #[cfg(target_os = "android")]
                    {
                        core.edit.ime_reset = true;
                    }
                    core.invalidate();
                }
            }
            if let Some(f) = focus_changed {
                self.observability.report_focus(f);
            }
        } else {
            self.handle.set_non_winit_scale(None);
            let mut lost_focus = false;
            if self.state.is_started() {
                #[cfg(target_os = "android")]
                if let Some(core) = self.state.core_mut() {
                    core.finish_composition();
                }
                let page_focused = &mut self.focused;
                self.state.with_driver(&mut |core, app| {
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
        if !visible {
            self.clear_unlatched_touch();
            #[cfg(target_os = "android")]
            self.release_background_resources();
        }
        self.state.set_shared_visible(visible);
        self.state.with_driver(&mut |core, app| {
            core.set_live_visible(app, visible);
        });
    }

    pub(in super::super) fn set_host_focused_inner(&mut self, focused: bool) {
        if self.focused == focused || !self.state.is_started() {
            return;
        }
        self.focused = focused;
        self.observability.report_focus(focused);
        self.state.with_driver(&mut |core, app| {
            core.window_focus(app, focused);
        });
    }

    pub(in super::super) fn mark_closed_inner(&mut self) {
        self.clear_unlatched_touch();
        #[cfg(target_os = "android")]
        if let Some(t) = self.gpu_telemetry.as_deref_mut() {
            t.flush_discarded_touch_presents();
        }
        #[cfg(target_os = "android")]
        self.release_hidden_damage();
        self.notify_released();
        self.ready_notified = false;
        self.handle.set_ready(false);
        self.handle.set_non_winit_scale(None);
        self.state.set_shared_visible(false);
        let mut lost_focus = false;
        let page_focused = &mut self.focused;
        self.state.with_driver(&mut |core, app| {
            if *page_focused {
                *page_focused = false;
                lost_focus = true;
                core.window_focus(app, false);
            }
            core.set_live_visible(app, false);
        });
        if lost_focus {
            self.observability.report_focus(false);
        }
    }

    pub(in super::super) fn drain_shared_inner(
        &mut self,
        env: StackEnv,
        wake: &Waker,
        visible: bool,
    ) -> WindowRequests {
        let was_started = self.state.is_started();
        if !was_started && !self.state.has_shared_updates() {
            return self.state.take_shared_window_requests();
        }
        self.ensure_runtime_inner(env, wake);
        if !self.state.is_started() {
            return self.state.take_shared_window_requests();
        }
        if !was_started {
            // A fresh runtime starts live-visible; apply the slot's real visibility before
            // draining queued updates or running its first background poll.
            self.state.set_shared_visible(visible);
            self.state.with_driver(&mut |core, app| core.set_live_visible(app, visible));
        }
        #[cfg(target_os = "android")]
        if let Some(core) = self.state.core_mut() {
            let _ = self.clipboard.receive_core(core);
        }
        let batch = self.state.drain_shared();
        #[cfg(target_os = "android")]
        if let Some(core) = self.state.core_mut() {
            self.clipboard.flush_core(core);
        }
        batch
    }

    pub(in super::super) fn has_pending_shared_windows_inner(&self) -> bool {
        self.state.has_pending_shared_windows()
    }

    pub(in super::super) fn take_pending_shared_windows_inner(&mut self) -> Vec<crate::AnyWindowSpec> {
        let waker = self.shared_waker.clone();
        self.state
            .take_pending_shared_windows(waker, self.shared_defaults.as_ref())
    }

    pub(in super::super) fn trim_memory_inner(
        &mut self,
        #[cfg(target_os = "android")] gpu: Option<&crate::render::Gpu>,
        action: crate::platform::android::memory::TrimMemoryAction,
    ) -> bool {
        if self.state.core().is_none() {
            return false;
        }
        let trim = match action {
            crate::platform::android::memory::TrimMemoryAction::Soft => {
                crate::compose::CacheTrim::Active
            }
            crate::platform::android::memory::TrimMemoryAction::Rest => {
                crate::compose::CacheTrim::Rest { all: false }
            }
            crate::platform::android::memory::TrimMemoryAction::UiHidden => {
                crate::compose::CacheTrim::Rest { all: true }
            }
            crate::platform::android::memory::TrimMemoryAction::Pressure => {
                crate::compose::CacheTrim::MemoryWarning { all: true }
            }
        };
        #[cfg_attr(not(target_os = "android"), allow(unused_variables))]
        let comp_dropped = self.state.trim_compositor_caches(trim);
        let Some(core) = self.state.core_mut() else {
            return false;
        };
        let all = action.release_all();
        {
            match action {
                crate::platform::android::memory::TrimMemoryAction::Soft => {
                    core.trim_unused();
                    #[cfg(target_os = "android")]
                    if let Some(renderer) = &mut self.renderer {
                        renderer.core.sync_outline_used_rows(core.text.atlas.outlines.rows());
                        renderer.trim_unused(&mut core.text.atlas.resident_caches, &core.images);
                        if comp_dropped
                            && let Some(gpu) = gpu
                            && !gpu.is_lost()
                        {
                            rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
                        }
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
                        } else if (released_damage || comp_dropped)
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
        let (invoked_hook, stale) = self
            .state
            .run_trim_hooks(action.invoke_on_rest(), action.invoke_memory_warning());
        let Some(core) = self.state.core_mut() else {
            return stale;
        };
        if invoked_hook {
            #[cfg(target_os = "android")]
            self.clipboard.flush_core(core);
            #[cfg(not(target_os = "android"))]
            crate::clipboard::flush_memory(core);
        }
        stale || core.stale()
    }

    pub(in super::super) fn run_on_quit_inner(&mut self, env: StackEnv, wake: &Waker) {
        if !self.state.has_on_quit() {
            return;
        }
        self.ensure_runtime_inner(env, wake);
        if self.state.take_and_run_on_quit()
            && let Some(core) = self.state.core_mut()
        {
            #[cfg(target_os = "android")]
            self.clipboard.flush_core(core);
            #[cfg(not(target_os = "android"))]
            crate::clipboard::flush_memory(core);
        }
    }

    #[cfg(target_os = "android")]
    pub(in super::super) fn notify_network_path_change_inner(&mut self) {
        self.state.with_driver(&mut |core, app| {
            core.notify_network_path_change_with_driver(app);
        });
    }

    #[cfg(target_os = "android")]
    pub(in super::super) fn notify_clock_change_inner(&mut self, kind: crate::ClockChangeKind) {
        self.state.with_driver(&mut |core, app| {
            core.notify_clock_change_with_driver(app, kind);
        });
    }

    pub(in super::super) fn take_shell_action_inner(&mut self) -> PageShellAction {
        self.sync_tx_inhibit_shortcuts_inner(); let Some(core) = self.state.core_mut() else {
            return PageShellAction::None;
        };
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
        self.state.release_compositor_gpu();
        self.renderer = None;
        self.damage.reset();
        self.renderer_generation = 0;
        self.renderer_gpu_generation = 0;
        if let Some(t) = self.gpu_telemetry.as_deref_mut() {
            t.flush_discarded_touch_presents();
            t.invalidate_gpu_meta();
            t.clear_pending();
        }
        if let Some(core) = self.state.core_mut() {
            crate::platform::embed_frame::subtree::fail(core, &mut self.subtree_readbacks, "GPU surface released");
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
        target: ChoreographerTarget,
        refresh_hz: Option<f64>,
    ) -> Result<EmbedFrame, String> {
        self.ensure_runtime_inner(env, wake);
        let Some(srgb_blend) = self.state.core().map(crate::runtime::RuntimeCore::srgb_blend) else {
            return Ok(EmbedFrame::default());
        };
        let effective_transparent = surface.sync_transparent(self.transparent, srgb_blend);
        if let Some(core) = self.state.core_mut() { core.transparent = effective_transparent; }
        let clock = self.clock.get_or_insert_with(|| FrameClock::new(crate::time::now()));
        let generation = surface.generation();
        let gpu_generation = surface.gpu_generation();
        if self.renderer.is_none() || self.renderer_gpu_generation != gpu_generation {
            if self.renderer.is_some() {
                self.state.release_compositor_gpu();
                self.renderer = None;
                if let Some(core) = self.state.core_mut() {
                    crate::platform::embed_frame::subtree::fail(core, &mut self.subtree_readbacks, "GPU device lost");
                    core.invalidate_text_atlas();
                    core.images.invalidate();
                    core.set_gpu_adapter_info(None);
                    let _ = core.reset_shader_statuses();
                }
            }
            let Some(core) = self.state.core_mut() else { return Ok(EmbedFrame::default()); };
            let renderer = surface.new_renderer(
                core,
                self.prewarm_effects,
                self.prewarm_effects_explicit,
                &self.prewarm_shaders,
            )?;
            self.renderer = Some(renderer);
            self.damage.reset();
            self.renderer_generation = generation;
            self.renderer_gpu_generation = gpu_generation;
            if let Some(t) = self.gpu_telemetry.as_deref_mut() {
                t.flush_discarded_touch_presents();
                t.invalidate_gpu_meta();
                t.clear_pending();
            }
        } else if self.renderer_generation != generation {
            if let (Some(renderer), Some(core)) = (&mut self.renderer, self.state.core_mut()) {
                surface.sync_renderer(renderer, core);
            }
            self.damage.reset();
            self.renderer_generation = generation;
            if let Some(t) = self.gpu_telemetry.as_deref_mut() {
                t.flush_discarded_touch_presents();
                t.invalidate_gpu_meta();
            }
        }
        if let Some(core) = self.state.core_mut() {
            core.set_subtree_capture_hosted(true);
            _ = self.clipboard.receive_core(core);
            _ = self.frame_capture.receive_core(core);
            _ = crate::platform::embed_frame::subtree::poll(core, &mut self.subtree_readbacks, Some(surface.gpu()));
        }
        let renderer = self.renderer.as_mut().expect("renderer initialized above");
        let damage = &mut self.damage;
        let mut capture_sink = Some(self.frame_capture.sink());
        let (frame_reports, observability) = (&mut self.frame_reports, &self.observability);
        let (gpu_telemetry, touch_latency) = (&mut self.gpu_telemetry, &mut self.touch_latency);
        let mut outcome = EmbedFrame::default();
        self.state.with_draw_target(&mut |page| {
            if let Some(sink) = capture_sink.take() {
                outcome = surface.draw_page(
                    renderer, damage, clock, page, target, refresh_hz, sink, frame_reports,
                    observability, gpu_telemetry, touch_latency,
                );
            }
        });
        if let Some(core) = self.state.core_mut() {
            if core.has_pending_subtree_captures() { surface.flush_present_for_capture(); }
            crate::platform::embed_frame::subtree::after_frame(core, &mut self.subtree_readbacks, surface.gpu_arc(), renderer, wake, true, &mut outcome.animating);
            surface.apply_prewarm_shaders(renderer, core, Some(&mut self.prewarm_shaders));
            if renderer.prewarm_shaders() != self.prewarm_shaders.as_slice() {
                self.prewarm_shaders = renderer.prewarm_shaders().to_vec();
            }
            self.clipboard.flush_core(core);
        }
        if outcome.drew {
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
            self.presented_frames.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.notify_ready_after_draw();
        }
        Ok(outcome)
    }

    #[cfg(all(target_os = "android", feature = "cpu-boot"))]
    pub(in super::super) fn draw_cpu_inner(
        &mut self,
        surface: &mut crate::platform::android::surface::cpu::CpuSurface,
        env: StackEnv,
        wake: &Waker,
        target: ChoreographerTarget,
        refresh_hz: Option<f64>,
    ) -> Result<EmbedFrame, String> {
        self.ensure_runtime_inner(env, wake);
        if !self.state.is_started() { return Ok(EmbedFrame::default()); }
        if let Some(core) = self.state.core_mut() {
            core.set_subtree_capture_hosted(false); if !self.subtree_readbacks.is_empty() { _ = core.resolve_subtree_captures(self.subtree_readbacks.fail_all("GPU surface unavailable")); }
            _ = self.clipboard.receive_core(core);
            _ = self.frame_capture.receive_core(core);
        }
        let clock = self.clock.get_or_insert_with(|| FrameClock::new(crate::time::now()));
        let transparent = self.transparent;
        let mut capture_sink = Some(self.frame_capture.sink());
        let (frame_reports, observability, touch_latency) = (&mut self.frame_reports, &self.observability, &mut self.touch_latency);
        let mut outcome = Ok(EmbedFrame::default());
        self.state.with_draw_target(&mut |page| {
            if let Some(sink) = capture_sink.take() {
                outcome = surface.draw_page(clock, page, transparent, target, refresh_hz, sink, frame_reports, observability, touch_latency);
            }
        });
        if let Some(core) = self.state.core_mut() {
            self.clipboard.flush_core(core);
        }
        if let Ok(ref frame) = outcome && frame.drew {
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
            self.presented_frames.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.notify_ready_after_draw();
        }
        outcome
    }

    #[cfg(target_os = "android")]
    pub(in super::super) fn receive_frame_captures_inner(&mut self) -> bool {
        self.state.core_mut().is_some_and(|core| self.frame_capture.receive_core(core))
    }

    pub(in super::super) fn cancel_frame_captures_inner(&mut self, error: crate::CaptureError) {
        #[cfg(target_os = "android")] let subtree_readbacks = &mut self.subtree_readbacks;
        self.state.with_driver(&mut |core, app| {
            core.cancel_frame_captures(app, error.clone());
            #[cfg(target_os = "android")] crate::platform::embed_frame::subtree::fail(core, subtree_readbacks, "window closed");
        });
    }

    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    pub(in super::super) fn inspect_with_driver_inner(
        &mut self,
        env: StackEnv,
        wake: &Waker,
        f: &mut dyn FnMut(&mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver),
    ) {
        self.ensure_runtime_inner(env, wake);
        if self.state.is_started() {
            self.state.with_driver(f);
            if let Some(core) = self.state.core_mut() {
                #[cfg(target_os = "android")]
                self.clipboard.flush_core(core);
                #[cfg(not(target_os = "android"))]
                crate::clipboard::flush_memory(core);
            }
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
        if !self.state.is_started() { return false; }
        let mut frame_scope = self.observability.enter_frame(&mut self.frame_reports);
        let saved_attempt = frame_scope.saved_attempt();
        self.frame_reports.set_refresh(refresh_hz);
        self.frame_reports.latch_input();
        crate::platform::android::surface::telemetry::latch_touch_latency(&mut self.touch_latency, &self.frame_reports);
        let started = crate::time::now();
        let mut animating = false;
        {
            let _runtime = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Runtime);
            self.state.with_driver(&mut |core, app| { animating = core.frame(app, dt); });
        }
        let update_ms = started.elapsed().as_secs_f64() * 1000.0;
        let encoded = self.frame_reports.stamp();
        let present_returned = self.frame_reports.stamp();
        frame_scope.end();
        if let Some(core) = self.state.core() {
            self.frame_reports.set_cache_counts(core.cache_counts());
        }
        let sync_touch = crate::platform::android::surface::telemetry::deliver_touch_drawn_unavailable(&mut self.touch_latency, &self.frame_reports, encoded);
        let _seq = self.frame_reports.drawn_with_present(encoded, present_returned, target, started, update_ms, false);
        crate::platform::android::surface::telemetry::deliver_sync_touch_present(&self.frame_reports, sync_touch);
        self.state.run_on_frame_drawn();
        self.frame_reports.end_attempt(saved_attempt);
        self.presented_frames.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.notify_ready_after_draw();
        animating
    }
}
