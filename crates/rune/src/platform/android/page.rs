//! Type-erased page runtime entry owned by [`PageStack`](super::stack::PageStack).

#[cfg(target_os = "android")]
use std::sync::{Arc, Mutex};

use crate::app::{CloseResponse, WindowRequests};
#[cfg(target_os = "android")]
use crate::platform::embed::EmbedFrame;
#[cfg(test)]
use crate::runtime::RuntimeCore;
use crate::runtime::Waker;
#[cfg(target_os = "android")]
use crate::runtime::selection::touch_ui::{Handle, TouchSelectionSnapshot};
use crate::window::WindowHandle;
#[cfg(target_os = "android")]
use crate::Haptic;
#[cfg(test)]
use crate::KeyEvent;
use crate::ColorScheme;

#[cfg(target_os = "android")]
use super::document::Document;
#[cfg(target_os = "android")]
use super::editor::{self, EditorSnapshot};
#[cfg(target_os = "android")]
use super::host::ViewBridge;
#[cfg(target_os = "android")]
use super::ime_window::{self, ImeEdit, ImeWindow, WindowSync};
#[cfg(target_os = "android")]
use super::input::{self, MappedKey, TextInputAction};
#[cfg(target_os = "android")]
use super::picker::{self, PickAnswer, PickStep};
#[cfg(target_os = "android")]
use super::presence::{self, PresenceStep};
#[cfg(target_os = "android")]
use super::selection::ToolbarMenu;
use super::share::{self, ShareStep};
#[cfg(target_os = "android")]
use super::surface::{AndroidSurface, ChoreographerTarget};

mod entry;

pub(super) use entry::PageShellAction;
pub(crate) use entry::{PageEntry, StackEnv};
use entry::TypedPage;

pub(super) trait AndroidPage {
    fn key(&self) -> &str;
    fn keep_running(&self) -> bool;
    fn start_visible(&self) -> bool;
    fn transparent(&self) -> bool;
    #[cfg(any(target_os = "android", test))] fn present_mode(&self) -> Option<rune_gpu::PresentMode>;
    #[cfg(any(target_os = "android", test))] fn compositor_features(&self) -> rune_gpu::Features;
    #[cfg(any(target_os = "android", test))] fn take_initial_gpu(&mut self) -> Option<std::sync::Arc<crate::render::Gpu>>;
    fn exclude_from_capture(&self) -> bool;
    fn set_exclude_from_capture(&mut self, exclude: bool); fn set_inhibit_shortcuts(&mut self, inhibit: bool) -> bool;
    fn handle(&self) -> &WindowHandle;
    fn connect_shared(&mut self, wake: Waker);
    fn ensure_runtime(&mut self, env: StackEnv, wake: &Waker);
    fn sync_env(&mut self, env: StackEnv);
    fn color_scheme(&self) -> ColorScheme;
    fn set_color_scheme(&mut self, scheme: ColorScheme, system_dark: bool);
    fn take_tx_color_scheme(&mut self) -> Option<ColorScheme>;
    #[cfg(target_os = "android")]
    fn srgb_blend(&self) -> bool;
    fn announce_created(&mut self);
    fn set_active(
        &mut self,
        active: bool,
        host_visible: bool,
        host_focused: bool,
        env: StackEnv,
        wake: &Waker,
    );
    fn set_host_visible(&mut self, visible: bool);
    fn set_host_focused(&mut self, focused: bool);
    fn mark_closed(&mut self);
    fn drain_shared(&mut self, env: StackEnv, wake: &Waker, visible: bool) -> WindowRequests;
    fn background_tick(&mut self) -> (bool, Option<f64>);
    fn poll_wake_after_secs(&self) -> Option<f64>;
    fn has_pending_shared_windows(&self) -> bool;
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec>;
    fn take_shell_action(&mut self) -> PageShellAction;
    fn has_back_gesture_handler(&self) -> bool;
    fn device_signal_mask(&self) -> i32;
    fn dispatch_shake(&mut self) -> bool;
    fn dispatch_screenshot(&mut self) -> bool;
    fn dispatch_back_gesture(&mut self, event: crate::BackGestureEvent, env: StackEnv, wake: &Waker) -> bool;
    fn dispatch_escape(&mut self, env: StackEnv, wake: &Waker) -> bool;
    fn run_on_close_request(&mut self, env: StackEnv, wake: &Waker) -> Option<CloseResponse>;
    fn run_on_close(&mut self, env: StackEnv, wake: &Waker);
    fn run_on_quit(&mut self, env: StackEnv, wake: &Waker);
    fn save_state(&mut self) -> crate::app::saved_state::SaveOutcome;
    fn apply_saved_state(&mut self, bytes: &[u8]) -> bool;
    fn deliver_initial_saved_state(&mut self) -> bool;
    fn clear_staged_initial_saved_state(&mut self);
    fn trim_memory(
        &mut self,
        #[cfg(target_os = "android")] gpu: Option<&crate::render::Gpu>,
        action: super::memory::TrimMemoryAction,
    ) -> bool;
    #[cfg(target_os = "android")]
    fn notify_network_path_change(&mut self);
    #[cfg(target_os = "android")]
    fn notify_clock_change(&mut self, kind: crate::ClockChangeKind);
    fn touch(&mut self, touch: super::touch::DecodedAndroidTouch, env: StackEnv, wake: &Waker);
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn pointer_hover(&mut self, x: f32, y: f32, telemetry: crate::el::PointerTelemetry, env: StackEnv, wake: &Waker);
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn pointer_move(&mut self, x: f32, y: f32, telemetry: crate::el::PointerTelemetry, env: StackEnv, wake: &Waker);
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn mouse_button(
        &mut self,
        x: f32,
        y: f32,
        button: crate::PointerButton,
        pressed: bool,
        telemetry: crate::el::PointerTelemetry,
        env: StackEnv,
        wake: &Waker,
    );
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn cancel_pointer(&mut self);
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn pointer_leave(&mut self);
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn wheel(&mut self, wheel: super::touch::AndroidWheel, env: StackEnv, wake: &Waker);
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn pointer_motion(&mut self, dx: f32, dy: f32);
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn pointer_capture_changed(&mut self, captured: bool) -> bool;
    fn take_pointer_lock_effect(&mut self) -> Option<crate::runtime::LockEffect>;
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn cursor(&self) -> crate::el::Cursor;
    #[cfg(any(target_os = "android", test))]
    fn touch_gesture_active(&self) -> bool;
    #[cfg(any(target_os = "android", test))]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn take_keyboard_dismiss(&mut self) -> (Option<crate::runtime::InteractiveKeyboardCommand>, bool);
    #[cfg(target_os = "android")]
    fn take_haptics(&mut self) -> Vec<Haptic>;
    #[cfg(target_os = "android")]
    fn take_file_pick(&mut self) -> PickStep;
    #[cfg(target_os = "android")]
    fn deliver_file_pick(
        &mut self,
        id: u64,
        answer: PickAnswer,
        bridge: &Arc<Mutex<Option<ViewBridge>>>,
    );
    fn cancel_file_dialogs(&mut self);
    #[cfg(target_os = "android")]
    fn take_user_presence(&mut self) -> PresenceStep;
    #[cfg(target_os = "android")]
    fn deliver_user_presence(&mut self, id: u64, result: crate::UserPresenceResult);
    fn cancel_user_presence(&mut self);
    #[cfg(target_os = "android")]
    fn take_payment(&mut self) -> Option<(u64, crate::PaymentRequest)>;
    #[cfg(target_os = "android")]
    fn deliver_payment(&mut self, id: u64, result: crate::PaymentResult);
    fn cancel_payments(&mut self);
    fn take_share(&mut self, wake: &Waker) -> ShareStep;
    fn cancel_shares(&mut self);
    #[cfg(target_os = "android")]
    fn take_auth_session(&mut self, wake: &Waker) -> Option<crate::auth_session::Shown>;
    fn cancel_auth_sessions(&mut self);
    #[cfg(target_os = "android")]
    fn media_keys(&self) -> bool;
    #[cfg(target_os = "android")]
    fn text_input(&mut self, action: TextInputAction, env: StackEnv, wake: &Waker) -> bool;
    #[cfg(target_os = "android")]
    fn ime_edit(&mut self, edit: ImeEdit, env: StackEnv, wake: &Waker) -> bool;
    #[cfg(target_os = "android")]
    fn commit_content(
        &mut self,
        mime: &str,
        bytes: Vec<u8>,
        link_uri: Option<&str>,
        env: StackEnv,
        wake: &Waker,
    ) -> bool;
    #[cfg(target_os = "android")]
    fn ime_window(&self) -> &ImeWindow;
    #[cfg(target_os = "android")]
    fn key_up(&mut self, mapped: MappedKey, env: StackEnv, wake: &Waker) -> bool;
    #[cfg(any(target_os = "android", test))]
    fn finish_composition(&mut self);
    #[cfg(target_os = "android")]
    fn sample_editor(&mut self) -> (EditorSnapshot, WindowSync);
    #[cfg(target_os = "android")]
    fn clear_ime_window(&mut self);
    #[cfg(target_os = "android")]
    fn selection_snapshot(&self) -> Option<TouchSelectionSnapshot>;
    #[cfg(target_os = "android")]
    fn take_text_menu(&mut self, can_select_all: bool) -> Option<ToolbarMenu>;
    #[cfg(target_os = "android")]
    fn resolve_text_menu(&mut self, picked: Option<&str>);
    #[cfg(target_os = "android")]
    fn open_selection_text_menu(&mut self) -> bool;
    #[cfg(target_os = "android")]
    fn handle_grab(&mut self, handle: Handle, x: f32, y: f32) -> bool;
    #[cfg(target_os = "android")]
    fn handle_drag(&mut self, x: f32, y: f32) -> bool;
    #[cfg(target_os = "android")]
    fn handle_release(&mut self);
    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_receive(&mut self, a11y: &mut crate::a11y::android::Adapter) -> bool;
    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_sync(
        &mut self,
        a11y: &mut crate::a11y::android::Adapter,
        now: crate::time::Instant,
    ) -> Option<crate::a11y::android::SyncOutcome>;
    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_wake(
        &mut self,
        a11y: &mut crate::a11y::android::Adapter,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> Option<crate::a11y::android::SyncOutcome>;
    #[cfg(target_os = "android")]
    fn drop_renderer(&mut self);
    #[cfg(any(target_os = "android", test))]
    fn wants_gpu_timing(&self) -> bool;
    #[cfg(target_os = "android")]
    fn draw(&mut self, surface: &mut AndroidSurface, env: StackEnv, wake: &Waker, target: ChoreographerTarget, refresh_hz: Option<f64>) -> Result<EmbedFrame, String>;
    #[cfg(all(target_os = "android", feature = "cpu-boot"))]
    fn draw_cpu(&mut self, surface: &mut super::surface::cpu::CpuSurface, env: StackEnv, wake: &Waker, target: ChoreographerTarget, refresh_hz: Option<f64>) -> Result<EmbedFrame, String>;
    #[cfg(target_os = "android")]
    fn receive_frame_captures(&mut self) -> bool;
    fn cancel_frame_captures(&mut self, error: crate::CaptureError);
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn inspect_deny_input(&self) -> bool;
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn presented_counter(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64>;
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn inspect_rt(&self) -> Option<&crate::runtime::RuntimeCore>;
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn inspect_with_driver(&mut self, env: StackEnv, wake: &Waker, f: &mut dyn FnMut(&mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver));
    #[cfg(test)]
    fn step_headless_frame(&mut self, dt: f64, env: StackEnv, wake: &Waker, target: Option<crate::time::Instant>, refresh_hz: Option<f64>) -> bool;
    #[cfg(test)]
    fn tap_key(&mut self, element_key: &str, env: StackEnv, wake: &Waker) -> bool;
    #[cfg(test)]
    fn send_key(&mut self, ev: KeyEvent, env: StackEnv, wake: &Waker);
    #[cfg(test)]
    fn has_focus(&self) -> bool;
    #[cfg(test)]
    fn runtime_core(&self) -> Option<&RuntimeCore>;
    #[cfg(test)]
    fn prewarm_effects(&self) -> (crate::PrewarmEffects, bool);
    #[cfg(test)]
    fn prewarm_shaders(&self) -> &[crate::ShaderSpec];
}

impl AndroidPage for TypedPage {
    fn key(&self) -> &str { &self.key }
    fn keep_running(&self) -> bool { self.keep_running }
    fn start_visible(&self) -> bool { self.start_visible }
    fn transparent(&self) -> bool { self.transparent }
    #[cfg(any(target_os = "android", test))] fn present_mode(&self) -> Option<rune_gpu::PresentMode> { self.present_mode }
    #[cfg(any(target_os = "android", test))] fn compositor_features(&self) -> rune_gpu::Features { self.state.compositor_features() }
    #[cfg(any(target_os = "android", test))] fn take_initial_gpu(&mut self) -> Option<std::sync::Arc<crate::render::Gpu>> { self.initial_gpu.take() }
    fn exclude_from_capture(&self) -> bool { self.exclude_from_capture }
    fn set_exclude_from_capture(&mut self, exclude: bool) { self.exclude_from_capture = exclude; } fn set_inhibit_shortcuts(&mut self, inhibit: bool) -> bool { self.set_inhibit_shortcuts_inner(inhibit) }
    fn handle(&self) -> &WindowHandle { &self.handle }

    fn connect_shared(&mut self, wake: Waker) { self.connect_shared_inner(wake); }
    fn ensure_runtime(&mut self, env: StackEnv, wake: &Waker) { self.ensure_runtime_inner(env, wake); }
    fn sync_env(&mut self, env: StackEnv) { self.sync_env_inner(env); }
    fn color_scheme(&self) -> ColorScheme { self.color_scheme_inner() }
    fn set_color_scheme(&mut self, scheme: ColorScheme, system_dark: bool) { self.set_color_scheme_inner(scheme, system_dark); }
    fn take_tx_color_scheme(&mut self) -> Option<ColorScheme> { self.take_tx_color_scheme_inner() }
    #[cfg(target_os = "android")]
    fn srgb_blend(&self) -> bool { self.srgb_blend_inner() }
    fn announce_created(&mut self) { self.announce_created_inner(); }
    fn set_active(&mut self, active: bool, host_visible: bool, host_focused: bool, env: StackEnv, wake: &Waker) {
        self.set_active_inner(active, host_visible, host_focused, env, wake);
    }
    fn set_host_visible(&mut self, visible: bool) { self.set_host_visible_inner(visible); }
    fn set_host_focused(&mut self, focused: bool) { self.set_host_focused_inner(focused); }
    fn mark_closed(&mut self) { self.mark_closed_inner(); }
    fn drain_shared(&mut self, env: StackEnv, wake: &Waker, visible: bool) -> WindowRequests { self.drain_shared_inner(env, wake, visible) }
    fn background_tick(&mut self) -> (bool, Option<f64>) { self.background_tick_inner() }
    fn poll_wake_after_secs(&self) -> Option<f64> { self.poll_wake_after_secs_inner() }
    fn has_pending_shared_windows(&self) -> bool { self.has_pending_shared_windows_inner() }
    fn take_pending_shared_windows(&mut self) -> Vec<crate::AnyWindowSpec> { self.take_pending_shared_windows_inner() }
    fn take_shell_action(&mut self) -> PageShellAction { self.take_shell_action_inner() }
    fn has_back_gesture_handler(&self) -> bool { self.has_back_gesture_handler_inner() }
    fn device_signal_mask(&self) -> i32 { self.device_signal_mask_inner() }
    fn dispatch_shake(&mut self) -> bool { self.dispatch_shake_inner() }
    fn dispatch_screenshot(&mut self) -> bool { self.dispatch_screenshot_inner() }

    fn dispatch_back_gesture(
        &mut self,
        event: crate::BackGestureEvent,
        env: StackEnv,
        wake: &Waker,
    ) -> bool {
        self.note_input_dispatch_now();
        self.ensure_runtime(env, wake);
        let Some(core) = self.state.core() else {
            return false;
        };
        #[cfg(target_os = "android")]
        let was_animating = core.animating
            || self.state.compositor_animating()
            || core.frame.compositor_redraw_requested();
        #[cfg(not(target_os = "android"))]
        let _ = core;
        let mut consumed = false;
        self.state.with_driver(&mut |core, app| {
            if core.commit_generation() == 0 {
                core.frame(app, 0.0);
            }
            consumed = super::machine::dispatch_back_gesture_core(core, app, event);
            crate::platform::embed_frame::flush_requests_with(core, app, true);
        });
        #[cfg(target_os = "android")]
        {
            if let Some(core) = self.state.core_mut() {
                self.clipboard.flush_core(core);
            }
            if !was_animating
                && consumed
                && let Some(clock) = &mut self.clock
            {
                clock.hold(crate::time::now());
            }
        }
        consumed
    }

    fn dispatch_escape(&mut self, env: StackEnv, wake: &Waker) -> bool {
        self.ensure_runtime(env, wake);
        let Some(core) = self.state.core() else {
            return false;
        };
        #[cfg(target_os = "android")]
        let was_animating = core.animating
            || self.state.compositor_animating()
            || core.frame.compositor_redraw_requested();
        #[cfg(not(target_os = "android"))]
        let _ = core;
        let mut consumed = false;
        self.state.with_driver(&mut |core, app| {
            if core.commit_generation() == 0 {
                core.frame(app, 0.0);
            }
            consumed = super::machine::dispatch_back_escape_core(core, app);
            crate::platform::embed_frame::flush_requests_with(core, app, true);
        });
        #[cfg(target_os = "android")]
        {
            if let Some(core) = self.state.core_mut() {
                self.clipboard.flush_core(core);
            }
            if !was_animating
                && consumed
                && let Some(clock) = &mut self.clock
            {
                clock.hold(crate::time::now());
            }
        }
        consumed
    }

    fn run_on_close_request(&mut self, env: StackEnv, wake: &Waker) -> Option<CloseResponse> {
        if !self.state.has_on_close_request() {
            return None;
        }
        self.ensure_runtime(env, wake);
        let response = self.state.run_on_close_request()?;
        if let Some(core) = self.state.core_mut() {
            #[cfg(target_os = "android")]
            self.clipboard.flush_core(core);
            #[cfg(not(target_os = "android"))]
            crate::clipboard::flush_memory(core);
        }
        Some(response)
    }

    fn run_on_close(&mut self, env: StackEnv, wake: &Waker) {
        if !self.state.has_on_close() {
            return;
        }
        self.ensure_runtime(env, wake);
        if self.state.run_on_close()
            && let Some(core) = self.state.core_mut()
        {
            #[cfg(target_os = "android")]
            self.clipboard.flush_core(core);
            #[cfg(not(target_os = "android"))]
            crate::clipboard::flush_memory(core);
        }
    }

    fn run_on_quit(&mut self, env: StackEnv, wake: &Waker) { self.run_on_quit_inner(env, wake); }

    fn save_state(&mut self) -> crate::app::saved_state::SaveOutcome { self.save_state_inner() }
    fn apply_saved_state(&mut self, bytes: &[u8]) -> bool { self.apply_saved_state_inner(bytes) }
    fn deliver_initial_saved_state(&mut self) -> bool { self.deliver_initial_saved_state_inner() }
    fn clear_staged_initial_saved_state(&mut self) { self.clear_staged_initial_saved_state_inner(); }

    fn trim_memory(
        &mut self,
        #[cfg(target_os = "android")] gpu: Option<&crate::render::Gpu>,
        action: super::memory::TrimMemoryAction,
    ) -> bool {
        self.trim_memory_inner(
            #[cfg(target_os = "android")]
            gpu,
            action,
        )
    }

    #[cfg(target_os = "android")]
    fn notify_network_path_change(&mut self) {
        self.notify_network_path_change_inner();
    }

    #[cfg(target_os = "android")]
    fn notify_clock_change(&mut self, kind: crate::ClockChangeKind) {
        self.notify_clock_change_inner(kind);
    }

    fn touch(&mut self, touch: super::touch::DecodedAndroidTouch, env: StackEnv, wake: &Waker) {
        self.note_touch_dispatch(touch.time_ns);
        self.ensure_runtime(env, wake);
        self.state.with_driver(&mut |core, app| {
            let _ = core.dispatch_window_platform_pointer(
                app, touch.id, touch.phase, touch.x, touch.y, touch.time_secs, touch.telemetry,
            );
        });
    }

    fn pointer_hover(&mut self, x: f32, y: f32, telemetry: crate::el::PointerTelemetry, env: StackEnv, wake: &Waker) {
        self.ensure_runtime(env, wake);
        self.state.with_driver(&mut |core, app| {
            super::touch::apply_android_hover(core, app, x, y, telemetry);
        });
    }

    fn pointer_move(&mut self, x: f32, y: f32, telemetry: crate::el::PointerTelemetry, env: StackEnv, wake: &Waker) {
        self.ensure_runtime(env, wake);
        self.state.with_driver(&mut |core, app| {
            super::touch::apply_android_pointer_move(core, app, x, y, telemetry);
        });
    }

    fn mouse_button(
        &mut self,
        x: f32,
        y: f32,
        button: crate::PointerButton,
        pressed: bool,
        telemetry: crate::el::PointerTelemetry,
        env: StackEnv,
        wake: &Waker,
    ) {
        if pressed { self.note_input_dispatch_now(); }
        self.ensure_runtime(env, wake);
        self.state.with_driver(&mut |core, app| {
            super::touch::apply_android_mouse_button(core, app, x, y, button, pressed, telemetry);
        });
    }

    fn cancel_pointer(&mut self) {
        if let Some(core) = self.state.core_mut() { super::touch::apply_android_pointer_cancel(core); }
    }

    fn pointer_leave(&mut self) {
        if let Some(core) = self.state.core_mut() { super::touch::apply_android_pointer_leave(core); }
    }

    fn wheel(&mut self, wheel: super::touch::AndroidWheel, env: StackEnv, wake: &Waker) {
        self.note_input_dispatch_now();
        self.ensure_runtime(env, wake);
        self.state.with_driver(&mut |core, app| {
            super::touch::apply_android_wheel(core, app, wheel);
        });
    }

    fn pointer_motion(&mut self, dx: f32, dy: f32) {
        if let Some(core) = self.state.core_mut() { core.pointer_motion(dx, dy); }
    }

    fn pointer_capture_changed(&mut self, captured: bool) -> bool {
        self.state.core_mut().is_some_and(|core| {
            if captured { core.pointer_lock_granted() } else { core.pointer_lock_lost() }
        })
    }

    fn take_pointer_lock_effect(&mut self) -> Option<crate::runtime::LockEffect> {
        self.state.core_mut().and_then(crate::runtime::RuntimeCore::take_pointer_lock_effect)
    }

    fn cursor(&self) -> crate::el::Cursor {
        self.state.core().map_or(crate::el::Cursor::Default, |core| core.cursor())
    }

    #[cfg(any(target_os = "android", test))]
    fn touch_gesture_active(&self) -> bool {
        self.state.core().is_some_and(|core| core.touch_gesture_active())
    }

    #[cfg(any(target_os = "android", test))]
    fn take_keyboard_dismiss(&mut self) -> (Option<crate::runtime::InteractiveKeyboardCommand>, bool) {
        self.state.core_mut().map_or((None, false), |core| (core.take_interactive_keyboard_command(), core.take_keyboard_dismiss_request()))
    }

    #[cfg(target_os = "android")]
    fn take_haptics(&mut self) -> Vec<Haptic> {
        self.state
            .core_mut()
            .map(|core| core.host.haptics.take())
            .unwrap_or_default()
    }

    #[cfg(target_os = "android")]
    fn take_file_pick(&mut self) -> PickStep {
        self.state
            .core_mut()
            .map_or(PickStep::None, picker::take_pick)
    }

    #[cfg(target_os = "android")]
    fn deliver_file_pick(
        &mut self,
        id: u64,
        answer: PickAnswer,
        bridge: &Arc<Mutex<Option<ViewBridge>>>,
    ) {
        if let Some(core) = self.state.core_mut() {
            let bridge = Arc::clone(bridge);
            picker::deliver_pick(core, id, answer, move |spec| {
                Document::from_spec(Arc::clone(&bridge), spec)
            });
        }
    }

    fn cancel_file_dialogs(&mut self) {
        self.state.with_driver(&mut |core, app| {
            core.cancel_file_dialogs(app);
        });
    }

    #[cfg(target_os = "android")]
    fn take_user_presence(&mut self) -> PresenceStep {
        self.state
            .core_mut()
            .map_or(PresenceStep::None, presence::take_presence)
    }

    #[cfg(target_os = "android")]
    fn deliver_user_presence(&mut self, id: u64, result: crate::UserPresenceResult) {
        if let Some(core) = self.state.core_mut() {
            presence::deliver_presence(core, id, result);
        }
    }

    fn cancel_user_presence(&mut self) {
        self.state.with_driver(&mut |core, app| {
            core.cancel_user_presence(app);
        });
    }

    #[cfg(target_os = "android")]
    fn take_payment(&mut self) -> Option<(u64, crate::PaymentRequest)> {
        self.state.core_mut()?.take_payment()
    }

    #[cfg(target_os = "android")]
    fn deliver_payment(&mut self, id: u64, result: crate::PaymentResult) {
        if let Some(core) = self.state.core_mut() {
            core.answer_payment(id, result);
        }
    }

    fn cancel_payments(&mut self) {
        self.state.with_driver(&mut |core, app| {
            core.cancel_payments(app);
        });
    }

    fn take_share(&mut self, wake: &Waker) -> ShareStep {
        self.state.core_mut().map_or(ShareStep::None, |core| share::take_share(core, wake.clone()))
    }

    fn cancel_shares(&mut self) {
        self.state.with_driver(&mut |core, app| {
            core.cancel_shares(app);
        });
    }

    #[cfg(target_os = "android")]
    fn take_auth_session(&mut self, wake: &Waker) -> Option<crate::auth_session::Shown> {
        self.state.core_mut()?.take_auth_session(wake.clone())
    }

    fn cancel_auth_sessions(&mut self) {
        self.state.with_driver(&mut |core, app| {
            #[cfg(target_os = "android")]
            super::auth::jni::forget_auth_sessions(&core.host.auth_sessions);
            core.cancel_auth_sessions(app);
        });
    }

    #[cfg(target_os = "android")]
    fn media_keys(&self) -> bool {
        self.state.core().is_some_and(|core| core.media_keys())
    }

    #[cfg(target_os = "android")]
    fn text_input(&mut self, action: TextInputAction, env: StackEnv, wake: &Waker) -> bool {
        self.note_input_dispatch_now();
        self.ensure_runtime(env, wake);
        let Some(core) = self.state.core() else { return false };
        match &action {
            TextInputAction::KeyDown { repeat, .. } => self.observability.report_key(true, *repeat, core.has_focus(), None),
            TextInputAction::EditorAction(_) => self.observability.report_key(true, false, core.has_focus(), None),
            _ => {}
        }
        let mut action = Some(action);
        let mut accepted = false;
        let window = &mut self.ime_window;
        self.state.with_driver(&mut |core, app| {
            if let Some(action) = action.take() {
                accepted = ime_window::finish_before_text_input(core, window, &action);
                accepted |= input::apply_text_input_with_driver(core, app, action);
            }
        });
        accepted
    }

    #[cfg(target_os = "android")]
    fn ime_edit(&mut self, edit: ImeEdit, env: StackEnv, wake: &Waker) -> bool {
        self.ensure_runtime(env, wake);
        let Some(core) = self.state.core_mut() else {
            return false;
        };
        ime_window::apply_ime_edit(core, &mut self.ime_window, edit)
    }

    #[cfg(target_os = "android")]
    fn commit_content(
        &mut self,
        mime: &str,
        bytes: Vec<u8>,
        link_uri: Option<&str>,
        env: StackEnv,
        wake: &Waker,
    ) -> bool {
        self.commit_content_inner(mime, bytes, link_uri, env, wake)
    }

    #[cfg(target_os = "android")]
    fn ime_window(&self) -> &ImeWindow {
        &self.ime_window
    }

    #[cfg(target_os = "android")]
    fn key_up(&mut self, mapped: MappedKey, env: StackEnv, wake: &Waker) -> bool {
        self.note_input_dispatch_now();
        self.ensure_runtime(env, wake);
        let Some(core) = self.state.core() else { return false };
        self.observability.report_key(false, false, core.has_focus(), None);
        let mut mapped = Some(mapped);
        let mut took = false;
        self.state.with_driver(&mut |core, app| {
            if let Some(mapped) = mapped.take() {
                took = input::apply_key_up(core, app, mapped);
            }
        });
        took
    }

    #[cfg(any(target_os = "android", test))]
    fn finish_composition(&mut self) {
        if let Some(core) = self.state.core_mut() {
            core.finish_composition();
        }
    }

    #[cfg(target_os = "android")]
    fn sample_editor(&mut self) -> (EditorSnapshot, WindowSync) {
        let Some(core) = self.state.core_mut() else {
            self.ime_window.clear();
            return (EditorSnapshot::default(), WindowSync::NONE);
        };
        let editor = editor::sample_editor(core);
        let ime_allowed = editor.config.is_some();
        let prev_start = if editor.reset { None } else { self.ime_window.origin() };
        let ime_text = if ime_allowed { core.ime_text_window(prev_start) } else { None };
        let preedit = if ime_allowed {
            core.focused_preedit()
        } else {
            None
        };
        let window_sync =
            self.ime_window
                .sync_after_frame(ime_allowed, ime_text, preedit, editor.reset);
        (editor, window_sync)
    }

    #[cfg(target_os = "android")]
    fn clear_ime_window(&mut self) {
        self.ime_window.clear();
    }

    #[cfg(target_os = "android")]
    fn selection_snapshot(&self) -> Option<TouchSelectionSnapshot> {
        self.state.core()?.touch_selection_snapshot()
    }

    #[cfg(target_os = "android")]
    fn take_text_menu(&mut self, can_select_all: bool) -> Option<ToolbarMenu> {
        let show = self.state.core_mut()?.take_text_menu()?;
        Some(ToolbarMenu::from_popup_menu(&show.menu, can_select_all))
    }

    #[cfg(target_os = "android")]
    fn resolve_text_menu(&mut self, picked: Option<&str>) {
        self.state.with_driver(&mut |core, app| {
            let _ = core.resolve_popup(app, picked);
        });
    }

    #[cfg(target_os = "android")]
    fn open_selection_text_menu(&mut self) -> bool {
        let mut opened = false;
        self.state.with_driver(&mut |core, app| {
            opened = core.open_selection_text_menu(app);
        });
        opened
    }

    #[cfg(target_os = "android")]
    fn handle_grab(&mut self, handle: Handle, x: f32, y: f32) -> bool {
        self.state
            .core_mut()
            .is_some_and(|core| core.touch_handle_grab(handle, x, y))
    }

    #[cfg(target_os = "android")]
    fn handle_drag(&mut self, x: f32, y: f32) -> bool {
        let mut dragged = false;
        self.state.with_driver(&mut |core, app| {
            dragged = core.touch_handle_drag(app, x, y);
        });
        dragged
    }

    #[cfg(target_os = "android")]
    fn handle_release(&mut self) {
        if let Some(core) = self.state.core_mut() {
            core.touch_handle_release();
        }
    }

    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_receive(&mut self, a11y: &mut crate::a11y::android::Adapter) -> bool {
        self.state
            .core_mut()
            .is_some_and(|core| a11y.receive(core, ""))
    }

    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_sync(
        &mut self,
        a11y: &mut crate::a11y::android::Adapter,
        now: crate::time::Instant,
    ) -> Option<crate::a11y::android::SyncOutcome> {
        let core = self.state.core_mut()?;
        let _stages = self.observability.scope_stages(self.frame_reports.last_seq());
        let _a11y = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::A11y);
        Some(a11y.sync_on_frame(core, now))
    }

    #[cfg(all(target_os = "android", feature = "accessibility"))]
    fn a11y_wake(
        &mut self,
        a11y: &mut crate::a11y::android::Adapter,
        attempt: crate::machine::Attempt,
        now: crate::time::Instant,
    ) -> Option<crate::a11y::android::SyncOutcome> {
        Some(a11y.sync_on_wake(self.state.core_mut()?, attempt, now))
    }

    #[cfg(target_os = "android")]
    fn drop_renderer(&mut self) {
        self.drop_renderer_inner();
    }

    #[cfg(any(target_os = "android", test))]
    fn wants_gpu_timing(&self) -> bool { self.observability.observation_slot().is_some_and(|s| s.gate().enabled()) }
    #[cfg(target_os = "android")]
    fn draw(&mut self, surface: &mut AndroidSurface, env: StackEnv, wake: &Waker, target: ChoreographerTarget, refresh_hz: Option<f64>) -> Result<EmbedFrame, String> { self.draw_inner(surface, env, wake, target, refresh_hz) }
    #[cfg(all(target_os = "android", feature = "cpu-boot"))]
    fn draw_cpu(&mut self, surface: &mut super::surface::cpu::CpuSurface, env: StackEnv, wake: &Waker, target: ChoreographerTarget, refresh_hz: Option<f64>) -> Result<EmbedFrame, String> { self.draw_cpu_inner(surface, env, wake, target, refresh_hz) }
    #[cfg(target_os = "android")]
    fn receive_frame_captures(&mut self) -> bool { self.receive_frame_captures_inner() }
    fn cancel_frame_captures(&mut self, error: crate::CaptureError) { self.cancel_frame_captures_inner(error); }
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn inspect_deny_input(&self) -> bool { self.inspect_deny_input }
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn presented_counter(&self) -> std::sync::Arc<std::sync::atomic::AtomicU64> { std::sync::Arc::clone(&self.presented_frames) }
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn inspect_rt(&self) -> Option<&crate::runtime::RuntimeCore> { self.state.core() }
    #[cfg(all(not(target_arch = "wasm32"), any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    fn inspect_with_driver(&mut self, env: StackEnv, wake: &Waker, f: &mut dyn FnMut(&mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver)) { self.inspect_with_driver_inner(env, wake, f); }

    #[cfg(test)]
    fn step_headless_frame(&mut self, dt: f64, env: StackEnv, wake: &Waker, target: Option<crate::time::Instant>, refresh_hz: Option<f64>) -> bool {
        self.step_headless_frame_inner(dt, env, wake, target, refresh_hz)
    }

    #[cfg(test)]
    fn tap_key(&mut self, element_key: &str, env: StackEnv, wake: &Waker) -> bool {
        self.ensure_runtime(env, wake);
        let mut tapped = false;
        self.state.with_driver(&mut |core, app| {
            if core.commit_generation() == 0 {
                core.frame(app, 0.0);
            }
            if let Some((x, y)) = core.find(element_key) {
                core.pointer_down(app, x, y);
                core.pointer_up(app, x, y);
                core.frame(app, 1.0 / 60.0);
                tapped = true;
            }
        });
        tapped
    }

    #[cfg(test)]
    fn send_key(&mut self, ev: KeyEvent, env: StackEnv, wake: &Waker) {
        self.ensure_runtime(env, wake);
        let mut ev = Some(ev);
        self.state.with_driver(&mut |core, app| {
            if core.commit_generation() == 0 {
                core.frame(app, 0.0);
            }
            if let Some(ev) = ev.take() {
                core.key(ev);
            }
            core.frame(app, 0.0);
        });
    }

    #[cfg(test)]
    fn has_focus(&self) -> bool {
        self.state.core().is_some_and(|core| core.has_focus())
    }

    #[cfg(test)]
    fn runtime_core(&self) -> Option<&RuntimeCore> {
        self.state.core()
    }

    #[cfg(test)]
    fn prewarm_effects(&self) -> (crate::PrewarmEffects, bool) {
        (self.prewarm_effects, self.prewarm_effects_explicit)
    }

    #[cfg(test)]
    fn prewarm_shaders(&self) -> &[crate::ShaderSpec] {
        &self.prewarm_shaders
    }
}
