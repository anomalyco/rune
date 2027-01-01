//! Non-generic runtime adapter hosting either [`PopupContext`] or typed per-popup state `S`
//! inside a single [`PopupHost`](super::PopupHost).

use std::any::Any;

use crate::input::host_events::{WheelInput, WheelOutcome, wheel_core};
use crate::runtime::{RuntimeCore, Unhandled};
use crate::{
    Cx, El, Env, Key, KeyEvent, KeyModifierState, Modifier, Mods, PhysicalInput, PhysicalKeyCode,
    PointerButton, Runtime, TouchPhase, el,
};

use super::super::actions::{ContentSource, PopupContext};
use super::super::types::PopupAnchorRect;

/// Key event payload dispatched into a popup's retained [`Runtime`].
#[doc(hidden)] pub struct PopupKeyDispatch {
    #[doc(hidden)] pub physical: Option<PhysicalKeyCode>,
    #[doc(hidden)] pub logical: Option<KeyEvent>,
    #[doc(hidden)] pub text: Option<String>,
    #[doc(hidden)] pub consumed_mods: Mods,
    #[doc(hidden)] pub logical_modifier: Option<Modifier>,
    #[doc(hidden)] pub mods: Mods,
    #[doc(hidden)] pub modifier_state: KeyModifierState,
    #[doc(hidden)] pub pressed: bool,
    #[doc(hidden)] pub repeat: bool,
    #[doc(hidden)] pub unhandled: Option<Unhandled>,
}

#[doc(hidden)] pub fn render_popup_view(state: &PopupContext, _: &mut Cx<PopupContext>) -> El {
    match &state.source {
        ContentSource::Empty => el().w_full().h_full(),
        // Clone the retained `El` so forced rebuilds on scale or `srgb_blend` changes never
        // replace static popup content with an empty element.
        ContentSource::Static(tree) => tree.clone(),
        ContentSource::Builder(builder) => (builder.borrow_mut())(state.rect, state.scale_factor),
        ContentSource::Interactive(builder) => (builder.borrow_mut())(state),
    }
}

/// Maps surface-local logical coordinates into view points (matching `overlay::input::to_view`).
pub(super) fn to_view_point(rt: &RuntimeCore, x: f32, y: f32) -> Option<(f32, f32)> {
    let zoom = rt.zoom();
    if !x.is_finite() || !y.is_finite() || !zoom.is_finite() || zoom <= 0.0 {
        return None;
    }
    let pt = if (zoom - 1.0).abs() <= f32::EPSILON {
        (x, y)
    } else {
        (x / zoom, y / zoom)
    };
    (pt.0.is_finite() && pt.1.is_finite()).then_some(pt)
}

/// Host-level runtime settings copied onto each newly allocated popup [`RuntimeCore`].
#[derive(Clone, Copy)]
pub(super) struct ChildCoreEnv {
    trackpad_scroll_multiplier: f32,
    #[cfg(not(target_arch = "wasm32"))]
    system_settings: Option<crate::runtime::api::shared_popup::SharedPopupSystemSettings>,
    #[cfg(not(target_arch = "wasm32"))]
    sample_os_if_unset: bool,
}

impl ChildCoreEnv {
    pub(super) fn apply(&self, core: &mut RuntimeCore) {
        core.set_trackpad_scroll_multiplier(self.trackpad_scroll_multiplier);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(settings) = self.system_settings {
            let _ = settings.apply(core);
        } else if self.sample_os_if_unset {
            crate::input::host_events::refresh_accessibility_preferences(core);
        }
    }
}

impl super::PopupHost {
    pub(super) fn child_core_env(&self) -> ChildCoreEnv {
        ChildCoreEnv {
            trackpad_scroll_multiplier: self.trackpad_scroll_multiplier,
            #[cfg(not(target_arch = "wasm32"))]
            system_settings: self.system_settings,
            #[cfg(not(target_arch = "wasm32"))]
            sample_os_if_unset: self.backend.is_native(),
        }
    }
}

pub(super) fn configure_child_core(
    size: (f32, f32),
    scale: f32,
    system_dark: bool,
    srgb_blend: bool,
) -> RuntimeCore {
    // Inherit the active app/thread fonts, families, and emoji preference without calling
    // `measure::note_fonts*` so opening a popup never overwrites custom fonts or bumps
    // `font_epoch()`.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(unused_mut))]
    let mut text = crate::text::TextSystem::for_child_surface();
    #[cfg(any(test, feature = "test-hooks"))]
    text.set_respect_user_font_smoothing(false);
    let mut core = RuntimeCore::new(size, Env::new(system_dark, scale), text);
    core.set_srgb_blend(srgb_blend);
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    let use_cpu = matches!(
        super::super::cpu_surface::current_surface_kind(),
        Ok(super::super::cpu_surface::PopupSurfaceKind::Cpu)
    );
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    let use_cpu = false;
    if use_cpu {
        crate::render::cpu_boot::attach_text(&mut core.text.atlas);
        core.set_renderer_kind(crate::RendererKind::Cpu);
    } else {
        core.set_renderer_kind(crate::RendererKind::Gpu);
    }
    // Keep the default smooth mouse-wheel glide (paced by `PopupMotionState`) and match native
    // window/overlay trackpad momentum defaults so touchpad flings coast on platforms without
    // OS-supplied momentum phases (such as Linux).
    #[cfg(not(target_arch = "wasm32"))]
    core.apply_trackpad_momentum(None, crate::runtime::NATIVE_TRACKPAD_MOMENTUM);
    core.set_host_trackpad_momentum(cfg!(target_os = "macos"));
    core.transparent = true;
    core
}

#[doc(hidden)] pub fn configure_child_runtime<S: 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    size: (f32, f32),
    scale: f32,
    system_dark: bool,
    srgb_blend: bool,
) -> Runtime<S> {
    let core = configure_child_core(size, scale, system_dark, srgb_blend);
    Runtime::from_parts(core, state, None, None, crate::runtime::RuntimeHooks::new(view))
}

#[doc(hidden)] pub trait PopupRuntimeOps {
    fn core(&self) -> &RuntimeCore;
    #[cfg(any(test, feature = "test-hooks"))]
    fn window_focused(&self) -> bool {
        unreachable!("test-only hook")
    }
    fn core_mut(&mut self) -> &mut RuntimeCore;
    fn state_any_mut(&mut self) -> Option<&mut dyn Any>;
    fn is_shared(&self) -> bool {
        false
    }
    fn shared_seen_revision(&self) -> u64 {
        0
    }
    fn set_shared_seen_revision(&mut self, _rev: u64) {}
    fn with_shared_driver(
        &mut self,
        _state: &mut dyn Any,
        _f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn crate::runtime::AppDriver),
    ) -> Option<bool> {
        None
    }
    fn has_pending_input(&self) -> bool;
    fn set_viewport(&mut self, size: (f32, f32), scale: f32);
    fn set_system_dark(&mut self, dark: bool);
    fn set_srgb_blend(&mut self, enabled: bool);
    fn invalidate(&mut self);
    fn sync_context_rect_scale(&mut self, rect: PopupAnchorRect, scale: f32);
    fn should_invalidate_on_redraw(&self) -> bool;
    fn set_context_source(&mut self, source: ContentSource) -> bool;
    fn frame_after_gap(&mut self, gap: f64) -> bool;
    fn animating(&self) -> bool;
    fn next_wake(&self) -> Option<std::time::Duration>;
    fn paint_count(&self) -> u64;
    fn window_focus(&mut self, focused: bool);
    fn focus_autofocus(&mut self) -> bool;
    fn pointer_move(&mut self, x: f32, y: f32) -> bool;
    fn pointer_leave(&mut self);
    fn pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) -> bool;
    fn pointer_wheel(&mut self, x: f32, y: f32, wheel: WheelInput) -> bool;
    fn touch(&mut self, touch_id: u64, phase: TouchPhase, x: f32, y: f32) -> bool;
    fn set_modifiers(&mut self, mods: Mods, state: KeyModifierState) -> bool;
    fn keyboard_key(&mut self, input: PopupKeyDispatch) -> bool;
    #[cfg(target_os = "linux")]
    fn serve_primary(&mut self);
}

#[doc(hidden)] pub struct TypedPopupRuntime<S: 'static> {
    #[doc(hidden)] pub rt: Runtime<S>,
}

impl<S: 'static> PopupRuntimeOps for TypedPopupRuntime<S> {
    fn core(&self) -> &RuntimeCore {
        self.rt.core()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn window_focused(&self) -> bool {
        self.rt.window_focused()
    }

    fn core_mut(&mut self) -> &mut RuntimeCore {
        self.rt.core_mut()
    }

    fn state_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(&mut self.rt.state)
    }

    fn has_pending_input(&self) -> bool {
        self.rt.has_pending_input()
    }

    fn set_viewport(&mut self, size: (f32, f32), scale: f32) {
        self.rt.set_viewport(size, scale);
    }

    fn set_system_dark(&mut self, dark: bool) {
        self.rt.set_system_dark(dark);
    }

    fn set_srgb_blend(&mut self, enabled: bool) {
        self.rt.set_srgb_blend(enabled);
    }

    fn invalidate(&mut self) {
        self.rt.invalidate();
    }

    fn sync_context_rect_scale(&mut self, rect: PopupAnchorRect, scale: f32) {
        let any: &mut dyn Any = &mut self.rt.state;
        if let Some(ctx) = any.downcast_mut::<PopupContext>()
            && matches!(
                ctx.source,
                ContentSource::Builder(_) | ContentSource::Interactive(_)
            )
        {
            ctx.rect = rect;
            ctx.scale_factor = scale;
            self.rt.invalidate();
        }
    }

    fn should_invalidate_on_redraw(&self) -> bool {
        let any: &dyn Any = &self.rt.state;
        match any.downcast_ref::<PopupContext>() {
            Some(ctx) => matches!(
                ctx.source,
                ContentSource::Builder(_) | ContentSource::Interactive(_)
            ),
            None => true,
        }
    }

    fn set_context_source(&mut self, source: ContentSource) -> bool {
        let any: &mut dyn Any = &mut self.rt.state;
        let Some(ctx) = any.downcast_mut::<PopupContext>() else {
            return false;
        };
        ctx.source = source;
        self.rt.invalidate();
        true
    }

    fn frame_after_gap(&mut self, gap: f64) -> bool {
        self.rt.frame_after_gap(gap)
    }

    fn animating(&self) -> bool {
        self.rt.animating()
    }

    fn next_wake(&self) -> Option<std::time::Duration> {
        self.rt.next_wake()
    }

    fn paint_count(&self) -> u64 {
        self.rt.paint_count()
    }

    fn window_focus(&mut self, focused: bool) {
        self.rt.window_focus(focused);
    }

    fn focus_autofocus(&mut self) -> bool {
        let (core, mut driver) = self.rt.split_mut();
        core.focus_autofocus(&mut driver)
    }

    fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        let Some((vx, vy)) = to_view_point(self.rt.core(), x, y) else {
            return false;
        };
        self.rt.pointer_move(vx, vy);
        true
    }

    fn pointer_leave(&mut self) {
        self.rt.pointer_leave();
    }

    fn pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) -> bool {
        let Some((vx, vy)) = to_view_point(self.rt.core(), x, y) else {
            return false;
        };
        if self.rt.pointer() != Some((vx, vy)) {
            self.rt.pointer_move(vx, vy);
        }
        match (button, pressed) {
            (PointerButton::Primary, true) => self.rt.pointer_down(vx, vy),
            (PointerButton::Primary, false) => self.rt.pointer_up(vx, vy),
            (PointerButton::Secondary, true) => self.rt.secondary_down(vx, vy),
            (PointerButton::Secondary, false) => self.rt.secondary_up(vx, vy),
            (other, true) => self.rt.button_down(vx, vy, other),
            (other, false) => self.rt.button_up(vx, vy, other),
        }
        true
    }

    fn pointer_wheel(&mut self, x: f32, y: f32, wheel: WheelInput) -> bool {
        if let Some((vx, vy)) = to_view_point(self.rt.core(), x, y)
            && self.rt.pointer() != Some((vx, vy))
        {
            self.rt.pointer_move(vx, vy);
        }
        #[cfg(any(
            test, feature = "test-hooks",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        let wheel = crate::platform::layer_shell_machine::pointer::apply_wheel_line(
            wheel,
            self.rt.wheel_line(),
        );
        wheel_core(self.rt.core_mut(), wheel) != WheelOutcome::Ignored
    }

    fn touch(&mut self, touch_id: u64, phase: TouchPhase, x: f32, y: f32) -> bool {
        let mapped = to_view_point(self.rt.core(), x, y);
        let time = self.rt.core().clock;
        let telemetry = crate::el::PointerTelemetry::touch(touch_id, None);
        let (core, mut driver) = self.rt.split_mut();
        core.with_pointer_telemetry(telemetry, |rt| {
            rt.dispatch_mapped_touch(
                &mut driver,
                touch_id,
                phase,
                mapped,
                time,
                crate::runtime::PrimaryPointer::Touch,
            )
        })
    }

    fn set_modifiers(&mut self, mods: Mods, state: KeyModifierState) -> bool {
        self.rt.set_key_modifier_state(state);
        self.rt.physical_observation(PhysicalInput::Modifiers(mods))
    }

    fn keyboard_key(&mut self, input: PopupKeyDispatch) -> bool {
        self.rt.set_key_modifier_state(input.modifier_state);
        let media_keys = self.rt.media_keys();
        let keep_logical = input.pressed || self.rt.wants_key_up();
        let filtered_logical = input
            .logical
            .filter(|ev| keep_logical && (media_keys || !matches!(ev.key, Key::Media(_))));

        if let Some(code) = input.physical {
            let phys = PhysicalInput::Key {
                key: code,
                mods: input.mods,
                pressed: input.pressed,
                repeat: input.repeat,
                text: input.text,
                consumed_mods: input.consumed_mods,
            };
            let (core, mut driver) = self.rt.split_mut();
            return core.physical_then_with_modifier(
                &mut driver,
                phys,
                filtered_logical,
                None,
                input.unhandled,
                input.logical_modifier,
            );
        }

        let Some(ev) = filtered_logical else {
            return false;
        };
        if input.unhandled.is_some() && input.pressed && !input.repeat && ev.key == Key::Escape {
            let phys = PhysicalInput::Key {
                key: PhysicalKeyCode::Escape,
                mods: ev.mods,
                pressed: true,
                repeat: false,
                text: input.text,
                consumed_mods: Mods::default(),
            };
            let (core, mut driver) = self.rt.split_mut();
            return core.physical_then_with_modifier(
                &mut driver,
                phys,
                Some(ev),
                None,
                input.unhandled,
                None,
            );
        }
        match (input.pressed, input.repeat) {
            (true, true) => {
                self.rt.repeat_key(ev);
                true
            }
            (true, false) => {
                self.rt.key(ev);
                true
            }
            (false, _) => self.rt.key_up(ev),
        }
    }

    #[cfg(target_os = "linux")]
    fn serve_primary(&mut self) {
        let (core, mut driver) = self.rt.split_mut();
        core.serve_primary(&mut driver);
    }
}
