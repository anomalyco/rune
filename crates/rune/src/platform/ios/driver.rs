//! Type-erased iOS app driver bridging [`PreparedIosApp`] / [`IosAppState`] and
//! [`ErasedLayerHost`] inside `RuneView`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::Arc;

use rune_transfer::drag_out::{DragOperation, DragOperations, DragOutStart, DragOutcome};

use crate::file_dialog::DialogOutcome;
use crate::frame::stage::WindowObservability;
use crate::open_url::incoming::Listeners;
use crate::platform::embed::ErasedLayerHost;
use crate::platform::embed_frame::FrameSummary;
use crate::platform::target_hooks::{IosAppState, PreparedIosApp};
use crate::popup_menu::Show as PopupShow;
#[cfg(feature = "accessibility")]
use crate::runtime::RuntimeCore;
use crate::runtime::selection::touch_ui::{Handle, TouchSelectionSnapshot};
use crate::runtime::{KeyboardEdit, KeyboardTarget, Waker};
use crate::time::Instant;
use crate::window::WindowHandle;
#[cfg(feature = "accessibility")]
use crate::{Key, KeyEvent};
use crate::{ColorScheme, Haptic, KeyModifierState, Mods, PhysicalInput, SystemAccent, TouchPhase};

use super::drag_drop::DropSessionKind;
use super::edit_actions::EditAction;
use super::keys::MappedKey;
use super::lifecycle;
use super::picker::{self, IosModalPick};
use super::text::session::{self as text_session, ActiveSession, SessionSnapshot};

#[inline]
fn effective_dark(scheme: ColorScheme, system_dark: bool) -> bool {
    match scheme {
        ColorScheme::System => system_dark,
        ColorScheme::Dark => true,
        ColorScheme::Light => false,
    }
}

mod api;
mod drag;
#[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
mod inspect;
mod trackpad;
mod turn;

pub(super) use api::IosApp;

pub(super) struct BoxedApp {
    pub(super) host: Option<ErasedLayerHost>,
    initial_gpu: Option<Arc<crate::render::Gpu>>,
    pub(super) state: Box<dyn IosAppState>,
    pending_observability: Option<WindowObservability>,
    pub(super) color_scheme: ColorScheme,
    surface_config: super::host::IosSurfaceConfig,
    prewarm_shaders: Vec<crate::ShaderSpec>,
    on_window: Option<crate::app::OnWindow>,
    on_window_released: Option<crate::app::OnWindow>,
    pub(super) on_ready: Option<crate::app::OnWindow>,
    pub(super) idle_inhibit: crate::platform::idle_inhibit::ios::IosIdleInhibit,
    pub(super) handle: WindowHandle,
    handle_events: Arc<std::sync::Mutex<Vec<crate::window::WakeEvent>>>,
    system_chrome: crate::SystemChrome,
    inhibit_shortcuts: bool,
    pending_system_chrome: Option<crate::SystemChrome>,
    #[cfg(feature = "accessibility")]
    root_name: String,
    announced: bool,
    pub(super) ready_notified: bool,
    pub(super) terminated: bool,
    pub(super) system_dark: bool,
    inspect_socket: Option<String>,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    inspect_deny_input: bool,
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    pub(super) presented_frames: Arc<std::sync::atomic::AtomicU64>,
    accent: SystemAccent,
    reduced_motion: bool,
    increased_contrast: bool,
    reduced_transparency: bool,
    bold_text: bool,
    button_shapes: bool,
    differentiate_without_color: bool,
    invert_colors: bool,
    text_scale: f32,
    hour_cycle: Option<crate::HourCycle>,
    large_content_viewer_enabled: bool,
    safe_area: [f32; 4],
    keyboard_inset: f32,
    display_features: Vec<crate::DisplayFeature>,
    network_status: Option<crate::NetworkStatus>,
    edr_headroom: crate::EdrHeadroom,
    incoming: Listeners,
    pub(super) menus: Option<crate::native_menu::MenuGuard>,
    pub(super) trackpad_dispatch: super::trackpad::TrackpadDispatchState,
    pub(super) sync_paste: (
        std::sync::mpsc::Sender<crate::clipboard::Reply>,
        std::sync::mpsc::Receiver<crate::clipboard::Reply>,
    ),
}

impl BoxedApp {
    pub(super) fn new(prepared: PreparedIosApp, incoming: Listeners) -> Box<dyn IosApp> {
        let surface_config = super::host::IosSurfaceConfig {
            wide_color: prepared.wide_color,
            wide_color_blend: prepared.wide_color_blend,
            wide_color_depth: prepared.wide_color_depth,
            frame_latency: prepared.frame_latency,
            prewarm_effects: prepared.prewarm_effects,
        };
        let handle = {
            let h = WindowHandle::new(&prepared.window_key);
            h.seed_system_chrome(prepared.system_chrome);
            h.seed_keep_awake(prepared.keep_awake);
            h.seed_inhibit_shortcuts(prepared.inhibit_shortcuts);
            h
        };
        Box::new(Self {
            state: prepared.state,
            pending_observability: Some(prepared.observability),
            host: None,
            initial_gpu: prepared.gpu.map(Arc::new),
            color_scheme: prepared.color_scheme,
            surface_config,
            prewarm_shaders: prepared.prewarm_shaders,
            on_window: prepared.on_window,
            on_window_released: prepared.on_window_released,
            on_ready: prepared.on_ready,
            idle_inhibit: crate::platform::idle_inhibit::ios::IosIdleInhibit::new(prepared.keep_awake),
            handle,
            handle_events: Arc::new(std::sync::Mutex::new(Vec::new())),
            system_chrome: prepared.system_chrome,
            inhibit_shortcuts: prepared.inhibit_shortcuts,
            pending_system_chrome: None,
            #[cfg(feature = "accessibility")]
            root_name: prepared.root_name,
            announced: false,
            ready_notified: false,
            terminated: false,
            system_dark: true,
            inspect_socket: prepared.inspect_socket,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
            inspect_deny_input: prepared.inspect_deny_input,
            #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
            presented_frames: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            accent: SystemAccent::DEFAULT,
            reduced_motion: false,
            increased_contrast: false,
            reduced_transparency: false,
            bold_text: false,
            button_shapes: false,
            differentiate_without_color: false,
            invert_colors: false,
            text_scale: lifecycle::DEFAULT_TEXT_SCALE,
            hour_cycle: None,
            large_content_viewer_enabled: false,
            safe_area: [0.0; 4],
            keyboard_inset: 0.0,
            display_features: Vec::new(),
            network_status: None,
            edr_headroom: crate::EdrHeadroom::SDR,
            incoming,
            menus: Some(prepared.menus),
            trackpad_dispatch: super::trackpad::TrackpadDispatchState::default(),
            sync_paste: std::sync::mpsc::channel(),
        })
    }

    fn apply_env(&mut self, scale: f32) {
        let dark = effective_dark(self.color_scheme, self.system_dark);
        self.handle.set_non_winit_scale(Some(f64::from(scale)));
        crate::platform::accent::set_ios_accent(self.accent);
        if let Some(rt) = self.state.core_mut() {
            rt.host.set_color_scheme(self.color_scheme);
            rt.set_system_dark(dark);
            rt.set_system_accent(self.accent);
            rt.set_system_reduced_motion(self.reduced_motion);
            rt.set_system_increased_contrast(self.increased_contrast);
            rt.set_system_reduced_transparency(self.reduced_transparency);
            rt.set_bold_text(self.bold_text);
            rt.set_button_shapes(self.button_shapes);
            rt.set_differentiate_without_color(self.differentiate_without_color);
            rt.set_invert_colors(self.invert_colors);
            rt.set_system_text_scale(self.text_scale);
            if let Some(cycle) = self.hour_cycle {
                rt.sync_os_hour_cycle(cycle);
            }
            rt.set_large_content_viewer_enabled(self.large_content_viewer_enabled);
            rt.set_safe_area(self.safe_area);
            rt.set_keyboard_inset(self.keyboard_inset);
            rt.set_display_features(self.display_features.iter().copied());
            rt.set_edr_headroom(self.edr_headroom);
        }
        if let Some(status) = self.network_status {
            _ = self.state.set_network_status(status);
        }
    }

    pub(super) fn drain_handle_events(&mut self) {
        let events = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.handle_events));
        for event in events {
            match event {
                crate::window::WakeEvent::SystemChrome(_, chrome) => {
                    self.handle.set_system_chrome_state(chrome);
                    if let Some(core) = self.state.core_mut() {
                        _ = core.set_system_chrome(chrome);
                    } else if self.system_chrome != chrome {
                        self.system_chrome = chrome;
                        self.pending_system_chrome = Some(chrome);
                    }
                }
                crate::window::WakeEvent::KeepAwake(_, on) => self.set_keep_awake(on),
                crate::window::WakeEvent::InhibitShortcuts(_, on) => {
                    self.inhibit_shortcuts = on;
                    self.handle.set_inhibit_shortcuts_state(on);
                    if let Some(c) = self.state.core_mut() {
                        _ = c.set_inhibit_shortcuts(on);
                        _ = c.sync_shortcuts_inhibit_status(if on {
                            crate::ShortcutsInhibitStatus::Unsupported
                        } else {
                            crate::ShortcutsInhibitStatus::Inactive
                        });
                    }
                }
                _ => {}
            }
        }
        self.apply_tx_keep_awake();
        if let Some(c) = self.state.core_mut()
            && let Some(on) = c.host.window_inhibit_shortcuts.take()
        {
            self.inhibit_shortcuts = on;
            self.handle.set_inhibit_shortcuts_state(on);
            _ = c.sync_shortcuts_inhibit_status(if on {
                crate::ShortcutsInhibitStatus::Unsupported
            } else {
                crate::ShortcutsInhibitStatus::Inactive
            });
        }
    }

    fn announce_created(&mut self) {
        if !self.announced {
            self.announced = true;
            if let Some(on_window) = self.on_window.as_mut() {
                on_window(&self.handle);
            }
        }
    }

    fn notify_released(&mut self) {
        if self.announced {
            self.announced = false;
            if let Some(on_released) = self.on_window_released.as_mut() {
                on_released(&self.handle);
            }
        }
    }

    fn flush_clipboard(&mut self) {
        if let (Some(host), Some(core)) = (self.host.as_ref(), self.state.core_mut()) {
            host.flush_clipboard(core);
        }
    }
}

impl Drop for BoxedApp {
    fn drop(&mut self) {
        self.idle_inhibit.release();
        self.notify_released();
    }
}

impl IosApp for BoxedApp {
    fn connect_waker(&mut self, wake: Waker) {
        self.state.shared_connect(wake.clone());
        let events = Arc::clone(&self.handle_events);
        self.handle.bind_callback(
            Arc::new(move |ev| {
                crate::sync::lock_unpoisoned(&events).push(ev);
                wake();
            }),
            0,
        );
    }

    unsafe fn attach_layer(
        &mut self,
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        safe_area: [f32; 4],
        keyboard_inset: f32,
        visible: bool,
        active: bool,
        wake: Waker,
    ) -> Result<(), String> {
        self.system_dark = dark;
        self.safe_area = safe_area;
        self.keyboard_inset = keyboard_inset;
        if let Some(host) = &mut self.host {
            let mut res = Ok(());
            self.state.with_runtime_mut(&mut |rt| {
                // SAFETY: caller guarantees `layer` is a valid live `CAMetalLayer` pointer.
                res = unsafe { host.attach_core_animation_layer(rt, layer, viewport, scale) };
            });
            res?;
            self.state.set_live_visible(visible);
            self.state.window_focus(active);
            self.state.shared_set_visible(visible);
            self.apply_env(scale);
            return Ok(());
        }
        if !self.state.has_pending() {
            return Err("iOS host has neither a pending app nor a live LayerHost".into());
        }
        #[cfg(feature = "media")]
        crate::render::runtime_hooks::enable_video_playback();
        let eff_dark = effective_dark(self.color_scheme, dark);
        // SAFETY: caller guarantees `layer` is a valid live `CAMetalLayer` pointer.
        let mut host = unsafe {
            ErasedLayerHost::from_core_animation_layer(
                layer,
                &mut *self.state,
                viewport,
                scale,
                eff_dark,
                wake,
                self.surface_config.wide_color,
                self.surface_config.wide_color_blend,
                self.surface_config.wide_color_depth,
                self.surface_config.frame_latency,
                self.initial_gpu.clone(),
            )
        }?;
        self.initial_gpu = None;
        host.set_prewarm(self.surface_config.prewarm_effects, &self.prewarm_shaders);
        host.enable_system_clipboard();
        if let Some(observability) = self.pending_observability.take() {
            host.set_observability(observability, Some(self.handle.key()));
        }
        let has_compositor = self.state.has_compositor();
        if has_compositor {
            crate::gpu::register_wgsl_compiler();
        }
        if let Some(rt) = self.state.core_mut() {
            if has_compositor {
                rt.track_marks = true;
            }
            rt.set_window_key(Some(self.handle.key()));
            rt.seed_system_chrome(self.system_chrome);
            rt.host.keep_awake = self.idle_inhibit.requested();
            rt.host.inhibit_shortcuts = self.inhibit_shortcuts;
            if self.inhibit_shortcuts {
                let _ = rt.sync_shortcuts_inhibit_status(crate::ShortcutsInhibitStatus::Unsupported);
            }
            rt.set_wide_color_depth(self.surface_config.wide_color_depth);
            picker::enable_host_file_dialogs(rt);
            rt.host.share_sheets = true;
            rt.host.auth_session_host = true;
            rt.host.payment_host = cfg!(feature = "pay");
        }
        self.state.set_live_visible(visible);
        self.state.window_focus(active);
        self.host = Some(host);
        self.state.shared_set_visible(visible);
        self.apply_env(scale);
        self.announce_created();
        if let Some(menus) = &mut self.menus {
            menus.drain();
            if let Some(core) = self.state.core_mut() {
                menus.sync_app_menu_title(core);
            }
        }
        crate::native_menu::ios::request_rebuild();
        Ok(())
    }

    fn detach_layer(&mut self) {
        self.idle_inhibit.release();
        self.trackpad_dispatch = super::trackpad::TrackpadDispatchState::default();
        self.state.shared_set_visible(false);
        self.handle.set_non_winit_scale(None);
        if self.host.is_some() {
            if let Some(core) = self.state.core_mut() {
                let _ = core.host.haptics.take();
            }
            self.state.window_focus(false);
            self.state.set_live_visible(false);
            if let Some(host) = &mut self.host {
                host.detach_surface();
            }
        }
    }

    fn resize(&mut self, viewport: (f32, f32), scale: f32) {
        self.handle.set_non_winit_scale(Some(f64::from(scale)));
        if let Some(host) = &mut self.host {
            self.state.with_runtime_mut(&mut |rt| {
                host.resize(rt, viewport, scale);
            });
        }
    }

    fn set_dark(&mut self, dark: bool) { self.system_dark = dark; let eff = effective_dark(self.color_scheme, dark); if let Some(rt) = self.state.core_mut() { rt.set_system_dark(eff); } }

    fn set_accent(&mut self, accent: SystemAccent) { self.accent = accent; crate::platform::accent::set_ios_accent(accent); if let Some(rt) = self.state.core_mut() { rt.set_system_accent(accent); } }

    fn set_reduced_motion(&mut self, reduced: bool) { self.reduced_motion = reduced; if let Some(rt) = self.state.core_mut() { rt.set_system_reduced_motion(reduced); } }
    fn set_increased_contrast(&mut self, increased: bool) { self.increased_contrast = increased; if let Some(rt) = self.state.core_mut() { rt.set_system_increased_contrast(increased); } }
    fn set_reduced_transparency(&mut self, reduced: bool) { self.reduced_transparency = reduced; if let Some(rt) = self.state.core_mut() { rt.set_system_reduced_transparency(reduced); } }
    fn set_bold_text(&mut self, enabled: bool) { self.bold_text = enabled; if let Some(rt) = self.state.core_mut() { rt.set_bold_text(enabled); } }
    fn set_button_shapes(&mut self, enabled: bool) { self.button_shapes = enabled; if let Some(rt) = self.state.core_mut() { rt.set_button_shapes(enabled); } }
    fn set_differentiate_without_color(&mut self, enabled: bool) { self.differentiate_without_color = enabled; if let Some(rt) = self.state.core_mut() { rt.set_differentiate_without_color(enabled); } }
    fn set_invert_colors(&mut self, enabled: bool) { self.invert_colors = enabled; if let Some(rt) = self.state.core_mut() { rt.set_invert_colors(enabled); } }
    fn set_text_scale(&mut self, scale: f32) { let clean = lifecycle::sanitize_text_scale(scale); self.text_scale = clean; if let Some(rt) = self.state.core_mut() { rt.set_system_text_scale(clean); } }
    fn set_hour_cycle(&mut self, cycle: crate::HourCycle) { self.hour_cycle = Some(cycle); if let Some(rt) = self.state.core_mut() { rt.sync_os_hour_cycle(cycle); } }
    fn set_large_content_viewer_enabled(&mut self, enabled: bool) { self.large_content_viewer_enabled = enabled; if let Some(rt) = self.state.core_mut() { rt.set_large_content_viewer_enabled(enabled); } }
    fn set_safe_area(&mut self, insets: [f32; 4]) { self.safe_area = insets; if let Some(rt) = self.state.core_mut() { rt.set_safe_area(insets); } }
    fn set_keyboard_inset(&mut self, points: f32) { self.keyboard_inset = points; if let Some(rt) = self.state.core_mut() { rt.set_keyboard_inset(points); } }
    fn animate_keyboard_inset(&mut self, target: f32, duration_secs: f32, curve: crate::KeyboardCurve) { self.keyboard_inset = target; if let Some(rt) = self.state.core_mut() { rt.animate_keyboard_inset(target, duration_secs, curve); } }
    fn take_keyboard_dismiss_request(&mut self) -> bool { self.state.core_mut().is_some_and(|rt| rt.take_keyboard_dismiss_request()) }
    fn has_interactive_keyboard_dismiss_at(&self, x: f32, y: f32) -> bool {
        let Some((vx, vy)) = self.state.map_window_point(x, y) else { return false; };
        self.state.core().is_some_and(|rt| rt.has_interactive_keyboard_dismiss_at(vx, vy))
    }

    fn set_display_features(&mut self, features: Vec<crate::DisplayFeature>) {
        if let Some(rt) = self.state.core_mut() {
            self.display_features.clone_from(&features);
            rt.set_display_features(features);
        } else {
            self.display_features = features;
        }
    }

    fn set_network_status(&mut self, status: crate::NetworkStatus) -> bool {
        let clean = status.sanitized();
        self.network_status = Some(clean);
        let changed = self.state.set_network_status(clean);
        changed && self.state.core().is_some_and(|rt| rt.stale())
    }

    fn sync_edr_headroom(&mut self, headroom: crate::EdrHeadroom) {
        let clean = headroom.sanitized();
        if self.edr_headroom == clean {
            return;
        }
        self.edr_headroom = clean;
        if let Some(rt) = self.state.core_mut() {
            let _ = rt.sync_edr_headroom(clean);
            self.state.run_on_edr_headroom(clean);
        }
    }

    fn set_visible(&mut self, visible: bool) {
        self.state.shared_set_visible(visible);
        self.state.set_live_visible(visible);
        self.sync_keep_awake_visible(visible);
    }

    fn set_keep_awake_lifecycle(&mut self, signal: crate::platform::idle_inhibit::ios::LifecycleSignal) { self.sync_keep_awake_lifecycle(signal); }

    fn set_active(&mut self, active: bool) {
        self.state.window_focus(active);
        if active
            && let Some(menus) = &mut self.menus
        {
            menus.claim();
        }
    }

    fn trim_memory(&mut self, all: bool, memory_warning: bool) -> bool { self.trim_memory_impl(all, memory_warning) }
    fn notify_network_path_change(&mut self) { self.state.notify_network_path_change(); }
    fn notify_clock_change(&mut self, kind: crate::ClockChangeKind) { self.state.notify_clock_change(kind); }
    fn scroll_to_top(&mut self) -> bool { self.state.scroll_to_top() }
    fn has_on_screenshot(&self) -> bool { self.state.has_on_screenshot() }
    fn shake(&mut self) -> bool { self.state.shake() }
    fn screenshot(&mut self) -> bool { self.state.screenshot() }
    fn will_terminate(&mut self) { self.will_terminate_impl(); }
    fn touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, time_secs: f64, telemetry: crate::el::PointerTelemetry) { self.state.dispatch_window_platform_pointer(id, phase, x, y, time_secs, telemetry); }

    fn pointer_hover(&mut self, x: f32, y: f32, telemetry: crate::el::PointerTelemetry) -> bool { self.state.dispatch_window_hover(x, y, telemetry) }
    fn pointer_leave(&mut self) -> bool { self.state.core_mut().is_some_and(|rt| rt.observe_pointer_leave()) }
    fn trackpad(&mut self, output: super::trackpad::TrackpadOutput, mods: Mods) { self.trackpad_impl(output, mods); }
    fn pointer_target_at(&self, x: f32, y: f32) -> crate::runtime::PointerTarget { self.state.pointer_target_at_window(x, y) }
    fn current_pointer_target(&self) -> crate::runtime::PointerTarget { self.state.core().map_or_else(Default::default, |rt| rt.current_pointer_target()) }
    fn system_context_menu_at(&self, x: f32, y: f32) -> Option<crate::SystemContextMenuTarget> { self.state.system_context_menu_at_window(x, y) }

    fn invoke_system_context_menu_action(&mut self, path: &str, action_id: &str) -> bool {
        let handled = self.state.invoke_system_context_menu_action(path, action_id);
        if handled {
            self.flush_clipboard();
        }
        handled
    }

    fn cancel_pointer(&mut self) { if let Some(rt) = self.state.core_mut() { rt.cancel_pointer(); } }
    fn large_content_item_at(&self, x: f32, y: f32) -> Option<crate::runtime::LargeContentItem> { self.state.large_content_at_window(x, y) }
    fn activate_large_content_item(&mut self, id: rune_motion::NodeId, point: (f32, f32)) -> bool { self.state.activate_large_content_node_window(id, point) }

    fn has_drop_targets(&self) -> bool { self.has_drop_targets_impl() }

    fn drop_hover_enter(&mut self, kind: &DropSessionKind, at: (f32, f32), allowed: DragOperations) -> Option<DragOperation> { self.drop_hover_enter_impl(kind, at, allowed) }
    fn drop_hover_move(&mut self, at: (f32, f32), allowed: DragOperations) -> (bool, Option<DragOperation>) { self.drop_hover_move_impl(at, allowed) }
    fn drop_hover_leave(&mut self) { self.drop_hover_leave_impl(); }
    fn deliver_drop(&mut self, paths: Vec<PathBuf>, text: Option<String>, at: (f32, f32), allowed: DragOperations, operation: Option<DragOperation>) { self.deliver_drop_impl(paths, text, at, allowed, operation); }
    fn begin_drag_out_at(&mut self, x: f32, y: f32) -> Option<DragOutStart> { self.begin_drag_out_at_impl(x, y) }
    fn finish_drag_out(&mut self, path: String, outcome: DragOutcome) { self.finish_drag_out_impl(path, outcome); }

    fn key(&mut self, key: MappedKey, pressed: bool, repeat: bool) {
        let (wants_key_up, media_keys) = {
            let Some(rt) = self.state.core_mut() else {
                return;
            };
            rt.set_key_modifier_state(key.modifier_state);
            (rt.wants_key_up(), rt.media_keys())
        };
        let logical = (pressed || wants_key_up)
            .then_some(key.logical)
            .flatten()
            .filter(|ev| media_keys || !matches!(ev.key, crate::Key::Media(_)));
        if let Some(physical) = key.physical {
            self.state.physical_then(
                PhysicalInput::Key {
                    key: physical,
                    mods: key.mods,
                    pressed,
                    repeat,
                    text: pressed.then_some(key.text).flatten(),
                    consumed_mods: key.consumed_mods,
                },
                logical,
                key.base,
            );
        } else if let Some(ev) = logical {
            if !pressed {
                self.state.key_up(ev);
            } else if let Some(rt) = self.state.core_mut() {
                if repeat {
                    rt.repeat_key(ev);
                } else {
                    rt.key(ev);
                }
            }
        }
    }

    fn modifiers_changed(&mut self, mods: Mods, modifier_state: KeyModifierState) {
        let Some(rt) = self.state.core_mut() else {
            return;
        };
        rt.set_key_modifier_state(modifier_state);
        self.state.physical_observation(PhysicalInput::Modifiers(mods));
    }

    fn keys_lost(&mut self) {
        let Some(rt) = self.state.core_mut() else {
            return;
        };
        rt.set_key_modifier_state(KeyModifierState::default());
        rt.physical_input(PhysicalInput::FocusLost);
    }

    fn can_perform_edit_action(&mut self, action: EditAction) -> bool { self.state.can_perform_edit_action(action) }

    fn perform_edit_action(&mut self, action: EditAction) -> bool {
        let handled = self.state.perform_edit_action(action);
        if handled {
            self.flush_clipboard();
        }
        handled
    }

    fn perform_responder_paste(&mut self, from_open_popup: bool) -> bool {
        if self.host.is_none() {
            return false;
        }
        let handled = super::edit_actions::perform_responder_paste_erased(
            &mut *self.state,
            from_open_popup,
        );
        if handled
            && let (Some(host), Some(core)) = (self.host.as_ref(), self.state.core_mut())
        {
            host.flush_clipboard_with_sync_paste(core, &self.sync_paste.0);
        }
        handled
    }

    fn wants_system_paste_shortcut(&mut self) -> bool { self.state.can_perform_edit_action(EditAction::Paste) }
    fn touch_selection_snapshot(&self) -> Option<TouchSelectionSnapshot> { self.state.core()?.touch_selection_snapshot() }
    fn focus_gen(&self) -> u64 { self.state.core().map_or(0, |rt| rt.focus_gen()) }
    fn touch_long_press(&self) -> f64 { self.state.core().map_or(super::field_touch::CARET_TAP_MAX_SECS, |rt| rt.touch_long_press()) }
    fn touch_handle_grab(&mut self, handle: Handle, x: f32, y: f32) -> bool { self.state.core_mut().is_some_and(|rt| rt.touch_handle_grab(handle, x, y)) }

    fn touch_handle_drag(&mut self, x: f32, y: f32) -> bool { let mut dragged = false; self.state.with_driver(&mut |c, a| dragged = c.touch_handle_drag(a, x, y)); dragged }

    fn touch_handle_release(&mut self) { if let Some(rt) = self.state.core_mut() { rt.touch_handle_release(); } }
    fn take_text_menu(&mut self) -> Option<PopupShow> { self.state.core_mut()?.take_text_menu() }
    fn has_open_text_menu(&self) -> bool { self.state.core().is_some_and(|rt| rt.front_is_text_menu()) }
    fn open_selection_text_menu(&mut self) -> bool { let mut opened = false; self.state.with_driver(&mut |c, a| opened = c.open_selection_text_menu(a)); opened }
    fn resolve_text_menu(&mut self, picked: Option<&str>) { if self.state.core().is_some() { let _ = self.state.resolve_popup(picked); self.flush_clipboard(); } }
    fn sample_text_session(&mut self, previous: Option<&ActiveSession>) -> Option<SessionSnapshot> { Some(text_session::sample_runtime_for(self.state.core_mut()?, previous)) }
    fn rebind_text_session(&self, sessions: &text_session::SessionManager, id: text_session::SessionId) { if let Some(rt) = self.state.core() { sessions.rebind_active_from(id, rt); } }
    fn queue_keyboard_edit(&mut self, target: KeyboardTarget, edit: KeyboardEdit) { if let Some(rt) = self.state.core_mut() { rt.queue_keyboard_edit(target, edit); } }
    fn queue_keyboard_closed(&mut self, target: KeyboardTarget) { if let Some(rt) = self.state.core_mut() { rt.queue_keyboard_closed(target); } }

    fn frame_at(&mut self, at: Instant) -> Option<FrameSummary> { self.frame_at_impl(at) }
    fn background_tick(&mut self) -> (bool, Option<f64>) { self.background_tick_impl() }
    fn drain_background_remote_notifications(&mut self) { self.drain_background_remote_notifications_impl(); }
    fn take_haptics(&mut self) -> Vec<Haptic> { self.state.core_mut().map(|rt| rt.host.haptics.take()).unwrap_or_default() }
    fn native_view_draws(&self) -> (&[crate::NativeViewDraw], f32) { self.state.core().map_or((&[], 1.0), crate::native_view::present_draws) }
    fn take_native_view_focus_command(&mut self) -> Option<crate::native_view::focus::ResponderCommand> { self.state.core_mut()?.take_native_view_focus_command() }

    fn apply_native_view_focus_events(&mut self, events: Vec<crate::native_view::focus::PlatformFocusEvent>) -> bool {
        let mut events = Some(events);
        let mut applied = false;
        self.state.with_driver(&mut |core, app| {
            if let Some(events) = events.take() {
                applied = core.apply_native_view_focus_events(app, events);
            }
        });
        applied
    }

    #[cfg(feature = "accessibility")]
    fn runtime_core_mut(&mut self) -> Option<(&mut RuntimeCore, &str)> {
        let core = self.state.core_mut()?;
        Some((core, self.root_name.as_str()))
    }

    #[cfg(feature = "accessibility")]
    fn send_escape(&mut self) -> bool {
        let Some(rt) = self.state.core_mut() else {
            return false;
        };
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        true
    }

    #[cfg(feature = "accessibility")]
    fn perform_magic_tap(&mut self, target: Option<rune_a11y::NodeId>) -> bool {
        let handled = match target {
            Some(node_id) => self.state.perform_magic_tap_node(node_id),
            None => self.state.perform_magic_tap(),
        };
        if handled {
            self.flush_clipboard();
        }
        handled
    }

    fn take_file_dialog(&mut self) -> Option<IosModalPick> { picker::take_modal_pick(self.state.core_mut()?) }
    fn answer_file_dialog(&mut self, id: u64, outcome: DialogOutcome) { if let Some(rt) = self.state.core_mut() { rt.answer_file_dialog(id, outcome); } }
    fn cancel_file_dialogs(&mut self) { self.state.with_driver(&mut |rt, app| rt.cancel_file_dialogs(app)); }

    fn take_share(&mut self, waker: Waker) -> Option<crate::share::Shown> { self.state.core_mut()?.take_share(waker) }
    fn take_look_up(&mut self) -> Option<crate::LookUpRequest> { self.state.core_mut()?.host.take_look_up_requests().pop() }
    fn cancel_shares(&mut self) { self.state.with_driver(&mut |rt, app| rt.cancel_shares(app)); }
    fn take_auth_session(&mut self, waker: Waker) -> Option<crate::auth_session::Shown> { self.state.core_mut()?.take_auth_session(waker) }
    fn cancel_auth_sessions(&mut self) { self.state.with_driver(&mut |rt, app| { super::browser::forget_auth_sessions(&rt.host.auth_sessions); rt.cancel_auth_sessions(app); }); }
    #[cfg(feature = "pay")]
    fn take_payment(&mut self) -> Option<(u64, crate::PaymentRequest)> { self.state.core_mut()?.take_payment() }
    #[cfg(feature = "pay")]
    fn answer_payment(&mut self, id: u64, result: crate::PaymentResult) { if let Some(rt) = self.state.core_mut() { rt.answer_payment(id, result); } }
    fn cancel_payments(&mut self) { self.state.with_driver(&mut |rt, app| rt.cancel_payments(app)); }
    fn take_inspect_socket(&mut self) -> Option<String> { self.inspect_socket.take() }
    fn receive_frame_captures(&mut self) -> bool { self.host.as_ref().zip(self.state.core_mut()).is_some_and(|(h, c)| h.receive_frame_captures(c)) }

    fn cancel_frame_captures(&mut self, error: crate::CaptureError) { let mut e = Some(error); self.state.with_driver(&mut |rt, app| if let Some(e) = e.take() { rt.cancel_frame_captures(app, e); }); }

    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_key(&self) -> &str { self.handle.key() }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_input_denied(&self) -> bool { self.inspect_deny_input }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_has_surface(&self) -> bool { self.host.as_ref().is_some_and(ErasedLayerHost::has_surface) }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_presented_counter(&self) -> Arc<std::sync::atomic::AtomicU64> { Arc::clone(&self.presented_frames) }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_rt(&self) -> Option<&crate::runtime::RuntimeCore> { self.inspect_rt_inner() }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_with_driver(&mut self, f: &mut dyn FnMut(&mut crate::runtime::RuntimeCore, &mut dyn crate::runtime::AppDriver)) { self.inspect_with_driver_inner(f); }
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    fn inspect_set_color_scheme(&mut self, scheme: ColorScheme) { self.inspect_set_color_scheme_inner(scheme); }

    fn current_system_chrome(&self) -> crate::SystemChrome { self.state.core().map_or(self.system_chrome, |rt| rt.system_chrome()) }

    fn take_system_chrome_change(&mut self) -> Option<crate::SystemChrome> {
        self.drain_handle_events();
        if let Some(rt) = self.state.core_mut()
            && let Some(chrome) = rt.take_system_chrome_change()
        {
            self.system_chrome = chrome;
            self.pending_system_chrome = None;
            self.handle.set_system_chrome_state(chrome);
            return Some(chrome);
        }
        self.pending_system_chrome.take()
    }

    fn shutdown(&mut self) {
        self.menus = None;
        self.incoming = Listeners::default();
        self.state.remote_notifications_shutdown();
        self.cancel_frame_captures(crate::CaptureError::WindowClosed);
        self.cancel_file_dialogs();
        self.cancel_shares();
        self.cancel_auth_sessions();
        self.cancel_payments();
        self.will_terminate();
        self.detach_layer();
        self.ready_notified = false;
        self.handle.set_ready(false);
        self.notify_released();
        self.host = None;
        self.pending_observability = None;
        self.state.drop_runtime_and_pending();
    }
}
