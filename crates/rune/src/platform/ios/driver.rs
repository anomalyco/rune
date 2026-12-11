//! Type-erased iOS app driver bridging `App<S>` and `LayerHost<S>` inside `RuneView`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::Arc;

use crate::app::remote_notification::RemoteNotificationHost;
use crate::app::{App, RuntimeConfig, Shared};
use crate::compose::Compositor;
use crate::el::Tx;
use crate::file_dialog::DialogOutcome;
use crate::open_url::incoming::Listeners;
use crate::platform::embed::{EmbedFrame, LayerHost};
#[cfg(feature = "accessibility")]
use crate::runtime::RuntimeCore;
use crate::popup_menu::Show as PopupShow;
use crate::runtime::selection::touch_ui::{Handle, TouchSelectionSnapshot};
use crate::runtime::{KeyboardEdit, KeyboardTarget, Waker};
use crate::time::Instant;
use crate::tooling::AppSpec;
use crate::window::WindowHandle;
#[cfg(feature = "accessibility")]
use crate::{Key, KeyEvent};
use crate::{ColorScheme, Haptic, KeyModifierState, Mods, PhysicalInput, SystemAccent, TouchPhase};

use super::edit_actions::EditAction;
use super::keys::MappedKey;
use super::lifecycle;


use super::picker::{self, IosModalPick};
use super::text::session::{self as text_session, SessionSnapshot};

#[inline]
fn effective_dark(scheme: ColorScheme, system_dark: bool) -> bool {
    match scheme {
        ColorScheme::System => system_dark,
        ColorScheme::Dark => true,
        ColorScheme::Light => false,
    }
}

/// Type-erased interface held by `RuneView` so Objective-C callbacks drive any `App<S>` without
/// knowing `S`.
pub(super) trait IosApp {
    fn connect_waker(&mut self, wake: Waker);
    #[allow(clippy::too_many_arguments)]
    unsafe fn attach_layer(
        &mut self,
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        safe_area: [f32; 4],
        keyboard_inset: f32,
        wake: Waker,
    ) -> Result<(), String>;
    fn detach_layer(&mut self);
    fn resize(&mut self, viewport: (f32, f32), scale: f32);
    fn set_dark(&mut self, dark: bool);
    fn set_accent(&mut self, accent: SystemAccent);
    fn set_reduced_motion(&mut self, reduced: bool);
    fn set_increased_contrast(&mut self, increased: bool);
    fn set_reduced_transparency(&mut self, reduced: bool);
    fn set_text_scale(&mut self, scale: f32);
    fn set_safe_area(&mut self, insets: [f32; 4]);
    fn set_keyboard_inset(&mut self, points: f32);
    fn animate_keyboard_inset(&mut self, target: f32, duration_secs: f32, curve: crate::KeyboardCurve);
    fn take_keyboard_dismiss_request(&mut self) -> bool;
    fn set_display_features(&mut self, features: Vec<crate::DisplayFeature>);
    fn set_network_status(&mut self, status: crate::NetworkStatus) -> bool;
    fn sync_edr_headroom(&mut self, headroom: crate::EdrHeadroom);
    fn set_visible(&mut self, visible: bool);
    fn set_active(&mut self, active: bool);
    /// Releases caches and invokes `on_rest` (and `on_memory_warning` when `memory_warning` is
    /// true). Returns `true` when the runtime is stale and should redraw once visible.
    fn trim_memory(&mut self, all: bool, memory_warning: bool) -> bool;
    /// Scrolls the focused or primary vertical scrollable container to the top.
    fn scroll_to_top(&mut self) -> bool;
    fn will_terminate(&mut self);
    fn touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, time_secs: f64, telemetry: crate::el::PointerTelemetry);
    fn pointer_hover(&mut self, x: f32, y: f32, telemetry: crate::el::PointerTelemetry) -> bool;
    fn pointer_leave(&mut self) -> bool;
    fn pointer_target_at(&self, x: f32, y: f32) -> crate::runtime::PointerTarget;
    fn current_pointer_target(&self) -> crate::runtime::PointerTarget;
    fn system_context_menu_at(&self, x: f32, y: f32) -> Option<crate::SystemContextMenuTarget>;
    fn invoke_system_context_menu_action(&mut self, path: &str, action_id: &str) -> bool;
    fn cancel_pointer(&mut self);
    fn key(&mut self, key: MappedKey, pressed: bool, repeat: bool);
    fn modifiers_changed(&mut self, mods: Mods, modifier_state: KeyModifierState);
    fn keys_lost(&mut self);
    fn can_perform_edit_action(&mut self, action: EditAction) -> bool;
    fn perform_edit_action(&mut self, action: EditAction) -> bool;
    fn touch_selection_snapshot(&self) -> Option<TouchSelectionSnapshot>;
    fn touch_handle_grab(&mut self, handle: Handle, x: f32, y: f32) -> bool;
    fn touch_handle_drag(&mut self, x: f32, y: f32) -> bool;
    fn touch_handle_release(&mut self);
    fn take_text_menu(&mut self) -> Option<PopupShow>;
    fn open_selection_text_menu(&mut self) -> bool;
    fn resolve_text_menu(&mut self, picked: Option<&str>);
    fn sample_text_session(&mut self) -> Option<SessionSnapshot>;
    fn queue_keyboard_edit(&mut self, target: KeyboardTarget, edit: KeyboardEdit);
    fn queue_keyboard_closed(&mut self, target: KeyboardTarget);
    fn frame_at(&mut self, at: Instant) -> Option<EmbedFrame>;
    /// Drains queued remote-notification callbacks without drawing or touching Metal (used when
    /// UIKit wakes the app in the background for a silent push or APNs token callback).
    fn drain_background_remote_notifications(&mut self);
    fn take_haptics(&mut self) -> Vec<Haptic>;
    fn native_view_draws(&self) -> (&[crate::NativeViewDraw], f32);
    fn take_native_view_focus_command(&mut self) -> Option<crate::native_view::focus::ResponderCommand>;
    fn apply_native_view_focus_events(&mut self, events: Vec<crate::native_view::focus::PlatformFocusEvent>) -> bool;
    #[cfg(feature = "accessibility")]
    fn runtime_core_mut(&mut self) -> Option<(&mut RuntimeCore, &str)>;
    #[cfg(feature = "accessibility")]
    fn send_escape(&mut self) -> bool;
    #[cfg(feature = "accessibility")]
    fn perform_magic_tap(&mut self, target: Option<accesskit::NodeId>) -> bool;
    fn take_file_dialog(&mut self) -> Option<IosModalPick>;
    fn answer_file_dialog(&mut self, id: u64, outcome: DialogOutcome);
    fn cancel_file_dialogs(&mut self);
    fn take_share(&mut self, waker: Waker) -> Option<crate::share::Shown>;
    fn cancel_shares(&mut self);
    fn shutdown(&mut self);
}

struct PendingApp<S: 'static> {
    spec: AppSpec<S>,
    state: S,
    runtime_config: RuntimeConfig<S>,
}

pub(super) struct BoxedApp<S: 'static> {
    pending: Option<PendingApp<S>>,
    host: Option<LayerHost<S>>,
    shared: Arc<Shared<S>>,
    color_scheme: ColorScheme,
    wide_color: bool,
    wide_color_blend: crate::WideColorBlend,
    wide_color_depth: crate::WideColorDepth,
    compositor: Option<Box<dyn Compositor<S>>>,
    on_window: Option<crate::app::OnWindow>,
    on_window_released: Option<crate::app::OnWindow>,
    on_ready: Option<crate::app::OnWindow>,
    on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    on_memory_warning: Option<fn(&mut S, &mut Tx) -> bool>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
    on_edr_headroom: Option<crate::window::displays::edr::OnEdrHeadroom<S>>,
    handle: WindowHandle,
    #[cfg(feature = "accessibility")]
    root_name: String,
    announced: bool,
    ready_notified: bool,
    terminated: bool,
    system_dark: bool,
    accent: SystemAccent,
    reduced_motion: bool,
    increased_contrast: bool,
    reduced_transparency: bool,
    text_scale: f32,
    safe_area: [f32; 4],
    keyboard_inset: f32,
    display_features: Vec<crate::DisplayFeature>,
    network_status: Option<crate::NetworkStatus>,
    edr_headroom: crate::EdrHeadroom,
    incoming: Listeners,
    remote_notifications: RemoteNotificationHost<S>,
    menus: Option<crate::native_menu::MenuGuard>,
}

impl<S: 'static> BoxedApp<S> {
    pub(super) fn new(mut app: App<S>) -> Box<dyn IosApp> {
        let incoming = crate::open_url::incoming::listen(&app);
        let remote_notifications = RemoteNotificationHost::from_app(&mut app);
        let color_scheme = app.color_scheme;
        let wide_color = app.wide_color;
        let wide_color_blend = app.wide_color_blend;
        let wide_color_depth = app.wide_color_depth;
        let compositor = app.compositor.take();
        let on_window = app.on_window.take();
        let on_window_released = app.on_window_released.take();
        let on_ready = app.on_ready.take();
        let on_rest = app.on_rest;
        let on_memory_warning = app.on_memory_warning;
        let on_close = app.on_close;
        let on_quit = app.on_quit;
        let on_edr_headroom = app.on_edr_headroom;
        let (spec, state, shared, runtime_config) = app.into_parts(None);
        let menus = Some(crate::native_menu::MenuGuard::attach(&shared, false));
        #[cfg(feature = "accessibility")]
        let root_name = spec.title.to_owned();
        Box::new(Self {
            pending: Some(PendingApp {
                spec,
                state: *state,
                runtime_config,
            }),
            host: None,
            shared,
            color_scheme,
            wide_color,
            wide_color_blend,
            wide_color_depth,
            compositor,
            on_window,
            on_window_released,
            on_ready,
            on_rest,
            on_memory_warning,
            on_close,
            on_quit,
            on_edr_headroom,
            handle: WindowHandle::new("main"),
            #[cfg(feature = "accessibility")]
            root_name,
            announced: false,
            ready_notified: false,
            terminated: false,
            system_dark: true,
            accent: SystemAccent::DEFAULT,
            reduced_motion: false,
            increased_contrast: false,
            reduced_transparency: false,
            text_scale: lifecycle::DEFAULT_TEXT_SCALE,
            safe_area: [0.0; 4],
            keyboard_inset: 0.0,
            display_features: Vec::new(),
            network_status: None,
            edr_headroom: crate::EdrHeadroom::SDR,
            incoming,
            remote_notifications,
            menus,
        })
    }

    fn apply_env(&mut self, scale: f32) {
        let dark = effective_dark(self.color_scheme, self.system_dark);
        self.handle.set_non_winit_scale(Some(f64::from(scale)));
        crate::platform::accent::set_ios_accent(self.accent);
        if let Some(host) = &mut self.host {
            let rt = host.runtime_mut();
            rt.core_mut().host.set_color_scheme(self.color_scheme);
            rt.set_system_dark(dark);
            rt.set_system_accent(self.accent);
            rt.set_system_reduced_motion(self.reduced_motion);
            rt.set_system_increased_contrast(self.increased_contrast);
            rt.set_system_reduced_transparency(self.reduced_transparency);
            rt.set_system_text_scale(self.text_scale);
            rt.set_safe_area(self.safe_area);
            rt.set_keyboard_inset(self.keyboard_inset);
            rt.set_display_features(self.display_features.iter().copied());
            if let Some(status) = self.network_status {
                _ = rt.set_network_status(status);
            }
            rt.set_edr_headroom(self.edr_headroom);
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
}

impl<S: 'static> Drop for BoxedApp<S> {
    fn drop(&mut self) {
        self.notify_released();
    }
}

impl<S: 'static> IosApp for BoxedApp<S> {
    fn connect_waker(&mut self, wake: Waker) {
        self.shared.connect(wake);
    }

    unsafe fn attach_layer(
        &mut self,
        layer: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        dark: bool,
        safe_area: [f32; 4],
        keyboard_inset: f32,
        wake: Waker,
    ) -> Result<(), String> {
        self.system_dark = dark;
        self.safe_area = safe_area;
        self.keyboard_inset = keyboard_inset;
        if let Some(host) = &mut self.host {
            // SAFETY: caller guarantees `layer` is a valid live `CAMetalLayer` pointer.
            unsafe { host.attach_core_animation_layer(layer, viewport, scale) }?;
            let rt = host.runtime_mut();
            rt.set_live_visible(true);
            rt.window_focus(true);
            self.shared.set_visible(true);
            self.apply_env(scale);
            return Ok(());
        }
        let Some(pending) = self.pending.take() else {
            return Err("iOS host has neither a pending app nor a live LayerHost".into());
        };
        let eff_dark = effective_dark(self.color_scheme, dark);
        // SAFETY: caller guarantees `layer` is a valid live `CAMetalLayer` pointer.
        let mut host = unsafe {
            LayerHost::from_core_animation_layer_configured_with(
                layer,
                &pending.spec,
                pending.state,
                viewport,
                scale,
                eff_dark,
                wake,
                Some(pending.runtime_config),
                self.wide_color,
                self.wide_color_blend,
                self.wide_color_depth,
            )
        }?
        .with_system_clipboard();
        if let Some(compositor) = self.compositor.take() {
            host = host.with_boxed_compositor(compositor);
        }
        {
            let rt = host.runtime_mut();
            rt.set_window_key(Some(self.handle.key()));
            rt.set_wide_color_depth(self.wide_color_depth);
            picker::enable_host_file_dialogs(rt.core_mut());
            rt.core_mut().host.share_sheets = true;
            rt.set_live_visible(true);
            rt.window_focus(true);
        }
        self.host = Some(host);
        self.shared.set_visible(true);
        self.apply_env(scale);
        self.announce_created();
        if let Some(menus) = &mut self.menus {
            menus.drain();
        }
        crate::native_menu::ios::request_rebuild();
        Ok(())
    }

    fn detach_layer(&mut self) {
        self.shared.set_visible(false);
        self.handle.set_non_winit_scale(None);
        if let Some(host) = &mut self.host {
            let _ = host.take_haptics();
            host.runtime_mut().window_focus(false);
            host.runtime_mut().set_live_visible(false);
            host.detach_surface();
        }
    }

    fn resize(&mut self, viewport: (f32, f32), scale: f32) {
        self.handle.set_non_winit_scale(Some(f64::from(scale)));
        if let Some(host) = &mut self.host {
            host.resize(viewport, scale);
        }
    }

    fn set_dark(&mut self, dark: bool) {
        self.system_dark = dark;
        let eff = effective_dark(self.color_scheme, dark);
        if let Some(host) = &mut self.host { host.runtime_mut().set_system_dark(eff); }
    }

    fn set_accent(&mut self, accent: SystemAccent) {
        self.accent = accent;
        crate::platform::accent::set_ios_accent(accent);
        if let Some(host) = &mut self.host { host.runtime_mut().set_system_accent(accent); }
    }

    fn set_reduced_motion(&mut self, reduced: bool) {
        self.reduced_motion = reduced;
        if let Some(host) = &mut self.host { host.runtime_mut().set_system_reduced_motion(reduced); }
    }
    fn set_increased_contrast(&mut self, increased: bool) {
        self.increased_contrast = increased;
        if let Some(host) = &mut self.host { host.runtime_mut().set_system_increased_contrast(increased); }
    }
    fn set_reduced_transparency(&mut self, reduced: bool) {
        self.reduced_transparency = reduced;
        if let Some(host) = &mut self.host { host.runtime_mut().set_system_reduced_transparency(reduced); }
    }
    fn set_text_scale(&mut self, scale: f32) {
        let clean = lifecycle::sanitize_text_scale(scale);
        self.text_scale = clean;
        if let Some(host) = &mut self.host { host.runtime_mut().set_system_text_scale(clean); }
    }
    fn set_safe_area(&mut self, insets: [f32; 4]) {
        self.safe_area = insets;
        if let Some(host) = &mut self.host { host.runtime_mut().set_safe_area(insets); }
    }
    fn set_keyboard_inset(&mut self, points: f32) {
        self.keyboard_inset = points;
        if let Some(host) = &mut self.host { host.runtime_mut().set_keyboard_inset(points); }
    }

    fn animate_keyboard_inset(&mut self, target: f32, duration_secs: f32, curve: crate::KeyboardCurve) {
        self.keyboard_inset = target;
        if let Some(host) = &mut self.host { host.runtime_mut().animate_keyboard_inset(target, duration_secs, curve); }
    }

    fn take_keyboard_dismiss_request(&mut self) -> bool {
        self.host.as_mut().is_some_and(|host| host.runtime_mut().take_keyboard_dismiss_request())
    }

    fn set_display_features(&mut self, features: Vec<crate::DisplayFeature>) {
        if let Some(host) = &mut self.host {
            self.display_features.clone_from(&features);
            host.runtime_mut().set_display_features(features);
        } else {
            self.display_features = features;
        }
    }

    fn set_network_status(&mut self, status: crate::NetworkStatus) -> bool {
        let clean = status.sanitized();
        self.network_status = Some(clean);
        if let Some(host) = &mut self.host {
            let changed = host.runtime_mut().set_network_status(clean);
            return changed && host.runtime().stale();
        }
        false
    }

    fn sync_edr_headroom(&mut self, headroom: crate::EdrHeadroom) {
        let clean = headroom.sanitized();
        if self.edr_headroom == clean {
            return;
        }
        self.edr_headroom = clean;
        if let Some(host) = &mut self.host {
            let rt = host.runtime_mut();
            let _ = rt.core_mut().sync_edr_headroom(clean);
            if let Some(on_edr) = self.on_edr_headroom {
                rt.update_if(|s, tx| on_edr(s, clean, tx));
            }
        }
    }

    fn set_visible(&mut self, visible: bool) {
        self.shared.set_visible(visible);
        if let Some(host) = &mut self.host {
            host.runtime_mut().set_live_visible(visible);
        }
    }

    fn set_active(&mut self, active: bool) {
        if let Some(host) = &mut self.host {
            host.runtime_mut().window_focus(active);
        }
        if active
            && let Some(menus) = &mut self.menus
        {
            menus.claim();
        }
    }

    fn trim_memory(&mut self, all: bool, memory_warning: bool) -> bool {
        let Some(host) = &mut self.host else {
            return false;
        };
        host.trim_memory(all);
        if let Some(on_rest) = self.on_rest {
            let _ = host.runtime_mut().update_if(|s, tx| on_rest(s, tx));
        }
        if memory_warning
            && let Some(on_memory_warning) = self.on_memory_warning
        {
            let _ = host.runtime_mut().update_if(|s, tx| on_memory_warning(s, tx));
        }
        host.runtime().stale()
    }

    fn scroll_to_top(&mut self) -> bool {
        self.host
            .as_mut()
            .is_some_and(|host| host.runtime_mut().scroll_to_top())
    }

    fn will_terminate(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        if let Some(host) = &mut self.host {
            if let Some(on_close) = self.on_close {
                host.runtime_mut().update(|s, tx| on_close(s, tx));
            }
            if let Some(on_quit) = self.on_quit {
                host.runtime_mut().update(|s, tx| on_quit(s, tx));
            }
        }
    }

    fn touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, time_secs: f64, telemetry: crate::el::PointerTelemetry) {
        if let Some(host) = &mut self.host {
            host.runtime_mut().dispatch_window_platform_pointer(id, phase, x, y, time_secs, telemetry);
        }
    }

    fn pointer_hover(&mut self, x: f32, y: f32, telemetry: crate::el::PointerTelemetry) -> bool {
        self.host.as_mut().is_some_and(|h| h.runtime_mut().dispatch_window_hover(x, y, telemetry))
    }
    fn pointer_leave(&mut self) -> bool {
        self.host.as_mut().is_some_and(|h| h.runtime_mut().core_mut().observe_pointer_leave())
    }
    fn pointer_target_at(&self, x: f32, y: f32) -> crate::runtime::PointerTarget {
        self.host.as_ref().map_or_else(Default::default, |h| h.runtime().pointer_target_at_window(x, y))
    }
    fn current_pointer_target(&self) -> crate::runtime::PointerTarget {
        self.host.as_ref().map_or_else(Default::default, |h| h.runtime().core().current_pointer_target())
    }
    fn system_context_menu_at(&self, x: f32, y: f32) -> Option<crate::SystemContextMenuTarget> {
        self.host.as_ref()?.runtime().system_context_menu_at_window(x, y)
    }
    fn invoke_system_context_menu_action(&mut self, path: &str, action_id: &str) -> bool {
        let Some(host) = self.host.as_mut() else { return false };
        let handled = host.runtime_mut().invoke_system_context_menu_action(path, action_id);
        if handled { host.flush_clipboard(); }
        handled
    }
    fn cancel_pointer(&mut self) {
        if let Some(host) = self.host.as_mut() { host.runtime_mut().cancel_pointer(); }
    }

    fn key(&mut self, key: MappedKey, pressed: bool, repeat: bool) {
        let Some(host) = &mut self.host else {
            return;
        };
        let rt = host.runtime_mut();
        rt.set_key_modifier_state(key.modifier_state);
        let logical = (pressed || rt.wants_key_up())
            .then_some(key.logical)
            .flatten()
            .filter(|ev| rt.media_keys() || !matches!(ev.key, crate::Key::Media(_)));
        if let Some(physical) = key.physical {
            let _ = rt.physical_then(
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
                None,
            );
        } else if let Some(ev) = logical {
            if !pressed {
                let _ = rt.key_up(ev);
            } else if repeat {
                rt.repeat_key(ev);
            } else {
                rt.key(ev);
            }
        }
    }

    fn modifiers_changed(&mut self, mods: Mods, modifier_state: KeyModifierState) {
        let Some(host) = &mut self.host else {
            return;
        };
        let rt = host.runtime_mut();
        rt.set_key_modifier_state(modifier_state);
        let _ = rt.physical_observation(PhysicalInput::Modifiers(mods));
    }

    fn keys_lost(&mut self) {
        let Some(host) = &mut self.host else {
            return;
        };
        let rt = host.runtime_mut();
        rt.set_key_modifier_state(KeyModifierState::default());
        rt.physical_input(PhysicalInput::FocusLost);
    }

    fn can_perform_edit_action(&mut self, action: EditAction) -> bool {
        self.host
            .as_mut()
            .is_some_and(|h| h.runtime_mut().can_perform_edit_action(action))
    }

    fn perform_edit_action(&mut self, action: EditAction) -> bool {
        let Some(host) = self.host.as_mut() else {
            return false;
        };
        let handled = host.runtime_mut().perform_edit_action(action);
        if handled {
            host.flush_clipboard();
        }
        handled
    }

    fn touch_selection_snapshot(&self) -> Option<TouchSelectionSnapshot> {
        self.host.as_ref()?.runtime().core().touch_selection_snapshot()
    }
    fn touch_handle_grab(&mut self, handle: Handle, x: f32, y: f32) -> bool {
        self.host.as_mut().is_some_and(|h| h.runtime_mut().core_mut().touch_handle_grab(handle, x, y))
    }

    fn touch_handle_drag(&mut self, x: f32, y: f32) -> bool {
        let Some(host) = self.host.as_mut() else {
            return false;
        };
        let (core, mut app) = host.runtime_mut().split_mut();
        core.touch_handle_drag(&mut app, x, y)
    }

    fn touch_handle_release(&mut self) {
        if let Some(host) = self.host.as_mut() {
            host.runtime_mut().core_mut().touch_handle_release();
        }
    }

    fn take_text_menu(&mut self) -> Option<PopupShow> {
        self.host.as_mut()?.runtime_mut().core_mut().take_text_menu()
    }

    fn open_selection_text_menu(&mut self) -> bool {
        let Some(host) = self.host.as_mut() else {
            return false;
        };
        let (core, mut app) = host.runtime_mut().split_mut();
        core.open_selection_text_menu(&mut app)
    }

    fn resolve_text_menu(&mut self, picked: Option<&str>) {
        let Some(host) = self.host.as_mut() else {
            return;
        };
        let _ = host.runtime_mut().resolve_popup(picked).ok();
        host.flush_clipboard();
    }

    fn sample_text_session(&mut self) -> Option<SessionSnapshot> {
        let host = self.host.as_mut()?;
        Some(text_session::sample_runtime(host.runtime_mut().core_mut()))
    }

    fn queue_keyboard_edit(&mut self, target: KeyboardTarget, edit: KeyboardEdit) {
        if let Some(h) = self.host.as_mut() { h.runtime_mut().core_mut().queue_keyboard_edit(target, edit); }
    }
    fn queue_keyboard_closed(&mut self, target: KeyboardTarget) {
        if let Some(h) = self.host.as_mut() { h.runtime_mut().core_mut().queue_keyboard_closed(target); }
    }

    fn frame_at(&mut self, at: Instant) -> Option<EmbedFrame> {
        let host = self.host.as_mut()?;
        let _ = host.receive_clipboard();
        let _ = self.remote_notifications.drain(host.runtime_mut());
        if let Some(menus) = &mut self.menus {
            menus.drain();
        }
        let _ = self.shared.drain_window(host.runtime_mut(), |_| {});
        if let Some(menus) = &mut self.menus {
            menus.drain();
        }
        let out = host.frame_at(at);
        if out.drew && !self.ready_notified {
            self.ready_notified = true;
            self.handle.set_ready(true);
            if let Some(on_ready) = self.on_ready.as_mut() {
                on_ready(&self.handle);
            }
        }
        Some(out)
    }

    fn drain_background_remote_notifications(&mut self) {
        if !self.remote_notifications.has_pending() {
            return;
        }
        if let Some(host) = self.host.as_mut() {
            let _ = self.remote_notifications.drain(host.runtime_mut());
        }
    }

    fn take_haptics(&mut self) -> Vec<Haptic> {
        self.host.as_mut().map_or_else(Vec::new, LayerHost::take_haptics)
    }

    fn native_view_draws(&self) -> (&[crate::NativeViewDraw], f32) {
        self.host.as_ref().map_or((&[], 1.0), |h| crate::native_view::present_draws(h.runtime().core()))
    }

    fn take_native_view_focus_command(&mut self) -> Option<crate::native_view::focus::ResponderCommand> {
        self.host.as_mut()?.runtime_mut().core_mut().take_native_view_focus_command()
    }

    fn apply_native_view_focus_events(&mut self, events: Vec<crate::native_view::focus::PlatformFocusEvent>) -> bool {
        let Some(host) = self.host.as_mut() else {
            return false;
        };
        let (core, mut app) = host.runtime_mut().split_mut();
        core.apply_native_view_focus_events(&mut app, events)
    }

    #[cfg(feature = "accessibility")]
    fn runtime_core_mut(&mut self) -> Option<(&mut RuntimeCore, &str)> {
        let host = self.host.as_mut()?;
        Some((host.runtime_mut().core_mut(), self.root_name.as_str()))
    }

    #[cfg(feature = "accessibility")]
    fn send_escape(&mut self) -> bool {
        let Some(host) = &mut self.host else {
            return false;
        };
        host.runtime_mut().key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        true
    }

    #[cfg(feature = "accessibility")]
    fn perform_magic_tap(&mut self, target: Option<accesskit::NodeId>) -> bool {
        let Some(host) = &mut self.host else {
            return false;
        };
        let handled = match target {
            Some(node_id) => host.runtime_mut().perform_magic_tap_node(node_id),
            None => host.runtime_mut().perform_magic_tap(),
        };
        if handled {
            host.flush_clipboard();
        }
        handled
    }

    fn take_file_dialog(&mut self) -> Option<IosModalPick> {
        let host = self.host.as_mut()?;
        picker::take_modal_pick(host.runtime_mut().core_mut())
    }

    fn answer_file_dialog(&mut self, id: u64, outcome: DialogOutcome) {
        if let Some(host) = &mut self.host {
            host.runtime_mut().core_mut().answer_file_dialog(id, outcome);
        }
    }

    fn cancel_file_dialogs(&mut self) {
        if let Some(host) = &mut self.host {
            let (rt, mut app) = host.runtime_mut().split_mut();
            rt.cancel_file_dialogs(&mut app);
        }
    }

    fn take_share(&mut self, waker: Waker) -> Option<crate::share::Shown> {
        let host = self.host.as_mut()?;
        host.runtime_mut().core_mut().take_share(waker)
    }

    fn cancel_shares(&mut self) {
        if let Some(host) = &mut self.host {
            let (rt, mut app) = host.runtime_mut().split_mut();
            rt.cancel_shares(&mut app);
        }
    }

    fn shutdown(&mut self) {
        self.menus = None;
        self.incoming = Listeners::default();
        self.remote_notifications.shutdown();
        self.cancel_file_dialogs();
        self.cancel_shares();
        self.will_terminate();
        self.detach_layer();
        self.ready_notified = false;
        self.handle.set_ready(false);
        self.notify_released();
        self.host = None;
        self.pending = None;
    }
}