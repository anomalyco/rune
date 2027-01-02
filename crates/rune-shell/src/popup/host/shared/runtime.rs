//! Retained [`RuntimeCore`] + [`RuntimeHooks<S>`] adapter for shared-state popups opened via
//! [`PopupHost::open_shared`](super::super::PopupHost::open_shared).
//!
//! Owns no `S` value and no `RefCell`: the owning app's `&mut S` is borrowed only for the duration
//! of a single view/input step while this popup's [`PopupContent`] is temporarily detached from
//! `PopupHost::entries`, so popup handlers can freely mutate `S` and call back into `s.host`
//! (for example opening a nested submenu or dismissing the popup) without re-entrancy panics.

use std::any::Any;

use crate::input::host_events::{WheelInput, WheelOutcome, wheel_core};
use crate::runtime::shared_state::CoreSlot;
use crate::runtime::{AppDriver, AppRefMut, RuntimeCore, RuntimeHooks};
use crate::time::Instant;
use crate::{
    Cx, El, Key, KeyModifierState, Mods, PhysicalInput, PhysicalKeyCode, PointerButton, TouchPhase,
};

use super::super::super::actions::ContentSource;
use super::super::super::placement::sanitize_scale_factor;
use super::super::super::types::PopupAnchorRect;
use super::super::content::{ContentDirty, PopupContent};
use super::super::motion::PopupMotionState;
use super::super::runtime::{
    PopupKeyDispatch, PopupRuntimeOps, configure_child_core, to_view_point,
};

#[cfg(debug_assertions)]
#[cold]
#[inline(never)]
fn log_shared_popup_type_mismatch(expected: &'static str) {
    eprintln!("rune: PopupHost::open_shared state type mismatch (expected {expected})");
}

pub(super) struct SharedPopupRuntime<S: 'static> {
    core: CoreSlot,
    hooks: RuntimeHooks<S>,
    seen_revision: u64,
}

impl<S: 'static> SharedPopupRuntime<S> {
    pub(super) fn new(
        view: fn(&S, &mut Cx<S>) -> El,
        size: (f32, f32),
        scale: f32,
        system_dark: bool,
        srgb_blend: bool,
        seen_revision: u64,
    ) -> Self {
        let mut core = configure_child_core(size, scale, system_dark, srgb_blend);
        #[cfg(not(target_arch = "wasm32"))]
        core.enable_shared_popup_focus();
        core.commit.dirty = true;
        Self {
            core: CoreSlot::new(core),
            hooks: RuntimeHooks::new(view),
            seen_revision,
        }
    }
}

impl<S: 'static> PopupRuntimeOps for SharedPopupRuntime<S> {
    fn core(&self) -> &RuntimeCore {
        &self.core
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn window_focused(&self) -> bool {
        self.core.host.window_focused == Some(true)
    }

    fn core_mut(&mut self) -> &mut RuntimeCore {
        &mut self.core
    }

    fn state_any_mut(&mut self) -> Option<&mut dyn Any> {
        None
    }

    fn is_shared(&self) -> bool {
        true
    }

    fn shared_seen_revision(&self) -> u64 {
        self.seen_revision
    }

    fn set_shared_seen_revision(&mut self, rev: u64) {
        self.seen_revision = rev;
    }

    fn with_shared_driver(
        &mut self,
        state: &mut dyn Any,
        f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
    ) -> Option<bool> {
        let Some(typed) = state.downcast_mut::<S>() else {
            #[cfg(debug_assertions)]
            log_shared_popup_type_mismatch(std::any::type_name::<S>());
            return None;
        };
        let mut mutated = false;
        {
            let mut app = AppRefMut {
                state: typed,
                poll: None,
                on_key: None,
                hooks: &mut self.hooks,
                state_mutated: Some(&mut mutated),
            };
            f(&mut self.core, &mut app);
        }
        Some(mutated)
    }

    fn has_pending_input(&self) -> bool {
        self.core.has_pending_input()
    }

    fn set_viewport(&mut self, size: (f32, f32), scale: f32) {
        self.core.set_viewport(size, scale);
    }

    fn set_system_dark(&mut self, dark: bool) {
        self.core.set_system_dark(dark);
    }

    fn set_srgb_blend(&mut self, enabled: bool) {
        self.core.set_srgb_blend(enabled);
    }

    fn invalidate(&mut self) {
        self.core.invalidate();
    }

    fn sync_context_rect_scale(&mut self, _rect: PopupAnchorRect, _scale: f32) {}

    fn should_invalidate_on_redraw(&self) -> bool {
        true
    }

    fn set_context_source(&mut self, _source: ContentSource) -> bool {
        false
    }

    // Without `&mut S`, driver-requiring methods are safe no-ops; `PopupHost::sync_shared_inner`
    // drives them through `with_shared_driver` instead.
    fn frame_after_gap(&mut self, _gap: f64) -> bool {
        false
    }

    fn animating(&self) -> bool {
        self.core.animating
    }

    fn next_wake(&self) -> Option<std::time::Duration> {
        self.core.next_wake_duration(self.core.wake_deadline())
    }

    fn paint_count(&self) -> u64 {
        self.core.paint_count()
    }

    fn window_focus(&mut self, _focused: bool) {}

    fn focus_autofocus(&mut self) -> bool {
        false
    }

    fn pointer_move(&mut self, _x: f32, _y: f32) -> bool {
        false
    }

    fn pointer_leave(&mut self) {
        self.core.pointer_leave();
    }

    fn pointer_button(&mut self, _x: f32, _y: f32, _button: PointerButton, _pressed: bool) -> bool {
        false
    }

    fn pointer_wheel(&mut self, _x: f32, _y: f32, _wheel: WheelInput) -> bool {
        false
    }

    fn touch(&mut self, _touch_id: u64, _phase: TouchPhase, _x: f32, _y: f32) -> bool {
        false
    }

    fn set_modifiers(&mut self, _mods: Mods, _state: KeyModifierState) -> bool {
        false
    }

    fn keyboard_key(&mut self, _input: PopupKeyDispatch) -> bool {
        false
    }

    #[cfg(target_os = "linux")]
    fn serve_primary(&mut self) {}
}

impl PopupContent {
    pub(super) fn new_shared<S: 'static>(
        view: fn(&S, &mut Cx<S>) -> El,
        initial_size: (f32, f32),
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
        seen_revision: u64,
    ) -> Self {
        let scale = sanitize_scale_factor(scale_factor);
        let size = (initial_size.0.max(1.0), initial_size.1.max(1.0));
        Self {
            inner: Box::new(SharedPopupRuntime::new(
                view,
                size,
                scale,
                system_dark,
                srgb_blend,
                seen_revision,
            )),
            last_rect: None,
            last_scale: scale,
            last_dark: system_dark,
            last_srgb: srgb_blend,
            dirty: ContentDirty::NeedsRebuild,
            motion: PopupMotionState::Idle,
            last_clock: None,
            autofocus_applied: false,
            clipboard: crate::clipboard::Client::default(),
            a11y: super::super::a11y::PopupA11y::default(),
            drop_target: super::super::drop_target::PopupDropState::default(),
        }
    }

    #[doc(hidden)] pub fn is_shared(&self) -> bool {
        self.inner.is_shared()
    }

    pub(super) fn shared_seen_revision(&self) -> u64 {
        self.inner.shared_seen_revision()
    }

    pub(super) fn set_shared_seen_revision(&mut self, rev: u64) {
        self.inner.set_shared_seen_revision(rev);
    }

    fn with_driver<S: 'static>(
        &mut self,
        state: &mut S,
        f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
    ) -> bool {
        self.inner.with_shared_driver(state, f).unwrap_or(false)
    }

    fn apply_initial_autofocus_shared<S: 'static>(&mut self, state: &mut S) -> (bool, bool) {
        if self.autofocus_applied {
            return (false, false);
        }
        if self.inner.core().has_focus() {
            self.autofocus_applied = true;
            return (false, false);
        }
        let mut applied = false;
        let mutated = self.with_driver(state, &mut |core, app| {
            if core.focus_autofocus(app) {
                applied = true;
                let _ = core.frame_after_gap(app, 0.0);
            }
        });
        if applied {
            self.autofocus_applied = true;
        }
        (applied, mutated)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_laid_out_shared<S: 'static>(
        &mut self,
        state: &mut S,
        rect: PopupAnchorRect,
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
        now: Instant,
    ) -> bool {
        self.sync_idle_clock(now);
        let scale = sanitize_scale_factor(scale_factor);
        let env_changed = self.last_rect != Some(rect)
            || (self.last_scale - scale).abs() > f32::EPSILON
            || self.last_dark != system_dark
            || self.last_srgb != srgb_blend;
        if self.dirty == ContentDirty::NeedsRebuild || env_changed {
            self.step_frame_shared(state, rect, scale, system_dark, srgb_blend, true, now)
        } else {
            false
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn flush_input_shared<S: 'static>(
        &mut self,
        state: &mut S,
        rect: PopupAnchorRect,
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
        now: Instant,
    ) -> bool {
        let scale = sanitize_scale_factor(scale_factor);
        self.step_frame_shared(state, rect, scale, system_dark, srgb_blend, false, now)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_frame_shared<S: 'static>(
        &mut self,
        state: &mut S,
        rect: PopupAnchorRect,
        scale: f32,
        system_dark: bool,
        srgb_blend: bool,
        force_present: bool,
        now: Instant,
    ) -> bool {
        let size = (rect.width().max(1.0), rect.height().max(1.0));
        let rect_changed = self.last_rect != Some(rect);
        let scale_changed = (self.last_scale - scale).abs() > f32::EPSILON;
        let dark_changed = self.last_dark != system_dark;
        let srgb_changed = self.last_srgb != srgb_blend;
        if srgb_changed {
            self.inner.set_srgb_blend(srgb_blend);
            self.last_srgb = srgb_blend;
        }
        if dark_changed {
            self.inner.set_system_dark(system_dark);
            self.last_dark = system_dark;
        }
        self.inner.set_viewport(size, scale);
        let env_changed = rect_changed || scale_changed || dark_changed || srgb_changed;
        let was_rebuild = self.dirty == ContentDirty::NeedsRebuild;
        let before = self.inner.paint_count();
        if matches!(self.motion, PopupMotionState::Idle) {
            self.sync_idle_clock(now);
        }
        let gap = self.motion.gap_for_frame(now);
        let mut mutated = self.with_driver(state, &mut |core, app| {
            let _ = core.frame_after_gap(app, gap);
        });
        let (_, af_mut) = self.apply_initial_autofocus_shared(state);
        mutated |= af_mut;
        self.motion
            .record_after_frame(now, self.inner.animating(), self.inner.next_wake());
        self.last_clock = Some(now);
        let paint_changed = self.inner.paint_count() != before
            || self.inner.core_mut().images.pages.iter().any(|p| p.dirty.is_some());
        self.last_rect = Some(rect);
        self.last_scale = scale;
        if force_present || was_rebuild || env_changed || paint_changed {
            self.dirty = ContentDirty::NeedsPresent;
        }
        self.flush_clipboard();
        mutated
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_shared<S: 'static>(
        &mut self,
        state: &mut S,
        rect: PopupAnchorRect,
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
        now: Instant,
    ) -> bool {
        let scale = sanitize_scale_factor(scale_factor);
        let size = (rect.width().max(1.0), rect.height().max(1.0));
        let rect_changed = self.last_rect != Some(rect);
        let scale_changed = (self.last_scale - scale).abs() > f32::EPSILON;
        let dark_changed = self.last_dark != system_dark;
        let srgb_changed = self.last_srgb != srgb_blend;
        if srgb_changed {
            self.inner.set_srgb_blend(srgb_blend);
            self.last_srgb = srgb_blend;
        }
        if dark_changed {
            self.inner.set_system_dark(system_dark);
            self.last_dark = system_dark;
        }
        self.inner.set_viewport(size, scale);
        let env_changed = rect_changed || scale_changed || dark_changed || srgb_changed;
        let needs_rebuild = self.dirty == ContentDirty::NeedsRebuild || env_changed;
        let motion_due = self.motion.is_due(now);
        let needs_frame = needs_rebuild || self.inner.has_pending_input() || motion_due;
        let mut stepped = false;
        let mut mutated = false;
        if needs_frame {
            if matches!(self.motion, PopupMotionState::Idle) {
                self.sync_idle_clock(now);
            }
            let gap = self.motion.gap_for_frame(now);
            mutated |= self.with_driver(state, &mut |core, app| {
                let _ = core.frame_after_gap(app, gap);
            });
            stepped = true;
        }
        let (af_applied, af_mut) = self.apply_initial_autofocus_shared(state);
        stepped |= af_applied;
        mutated |= af_mut;
        if stepped {
            self.motion
                .record_after_frame(now, self.inner.animating(), self.inner.next_wake());
            self.last_clock = Some(now);
        }
        self.last_rect = Some(rect);
        self.last_scale = scale;
        self.dirty = ContentDirty::Clean;
        if stepped {
            self.flush_clipboard();
        }
        mutated
    }

    pub(super) fn window_focus_shared<S: 'static>(&mut self, state: &mut S, focused: bool) -> bool {
        self.with_driver(state, &mut |core, app| {
            let _ = core.window_focus(app, focused);
        })
    }

    pub(super) fn pointer_move_shared<S: 'static>(
        &mut self,
        state: &mut S,
        x: f32,
        y: f32,
    ) -> (bool, bool) {
        let Some((vx, vy)) = to_view_point(self.inner.core(), x, y) else {
            return (false, false);
        };
        let mutated = self.with_driver(state, &mut |core, app| {
            core.pointer_move(app, vx, vy);
        });
        (true, mutated)
    }

    pub(super) fn pointer_button_shared<S: 'static>(
        &mut self,
        state: &mut S,
        x: f32,
        y: f32,
        button: PointerButton,
        pressed: bool,
    ) -> (bool, bool) {
        let Some((vx, vy)) = to_view_point(self.inner.core(), x, y) else {
            return (false, false);
        };
        let mutated = self.with_driver(state, &mut |core, app| {
            if core.pointer() != Some((vx, vy)) {
                core.pointer_move(app, vx, vy);
            }
            match (button, pressed) {
                (PointerButton::Primary, true) => core.pointer_down(app, vx, vy),
                (PointerButton::Primary, false) => core.pointer_up(app, vx, vy),
                (PointerButton::Secondary, true) => core.secondary_down(vx, vy),
                (PointerButton::Secondary, false) => core.secondary_up(app, vx, vy),
                (other, true) => core.button_down(app, vx, vy, other),
                (other, false) => core.button_up(app, vx, vy, other),
            }
        });
        (true, mutated)
    }

    pub(super) fn pointer_wheel_shared<S: 'static>(
        &mut self,
        state: &mut S,
        x: f32,
        y: f32,
        wheel: WheelInput,
    ) -> (bool, bool) {
        let pt = to_view_point(self.inner.core(), x, y);
        let mut handled = false;
        let mutated = self.with_driver(state, &mut |core, app| {
            if let Some((vx, vy)) = pt
                && core.pointer() != Some((vx, vy))
            {
                core.pointer_move(app, vx, vy);
            }
            #[cfg(any(
                test,
                feature = "test-hooks",
                all(
                    unix,
                    not(target_os = "macos"),
                    not(target_os = "ios"),
                    not(target_os = "android")
                )
            ))]
            let wheel = crate::platform::layer_shell_machine::pointer::apply_wheel_line(
                wheel,
                core.wheel_line(),
            );
            handled = wheel_core(core, wheel) != WheelOutcome::Ignored;
        });
        (handled, mutated)
    }

    pub(super) fn touch_shared<S: 'static>(
        &mut self,
        state: &mut S,
        touch_id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
    ) -> (bool, bool) {
        let mapped = to_view_point(self.inner.core(), x, y);
        let time = self.inner.core().clock;
        let telemetry = crate::el::PointerTelemetry::touch(touch_id, None);
        let mut delivered = false;
        let mutated = self.with_driver(state, &mut |core, app| {
            delivered = core.with_pointer_telemetry(telemetry, |rt| {
                rt.dispatch_mapped_touch(
                    app,
                    touch_id,
                    phase,
                    mapped,
                    time,
                    crate::runtime::PrimaryPointer::Touch,
                )
            });
        });
        (delivered, mutated)
    }

    pub(super) fn set_modifiers_shared<S: 'static>(
        &mut self,
        state: &mut S,
        mods: Mods,
        modifier_state: KeyModifierState,
    ) -> (bool, bool) {
        let mut queued = false;
        let mutated = self.with_driver(state, &mut |core, app| {
            core.set_key_modifier_state(modifier_state);
            queued = core.physical_observation(app, PhysicalInput::Modifiers(mods));
        });
        (queued, mutated)
    }

    pub(super) fn keyboard_key_shared<S: 'static>(
        &mut self,
        state: &mut S,
        input: PopupKeyDispatch,
    ) -> (bool, bool) {
        let mut input = Some(input);
        let mut queued = false;
        let mutated = self.with_driver(state, &mut |core, app| {
            let Some(input) = input.take() else {
                return;
            };
            core.set_key_modifier_state(input.modifier_state);
            let media_keys = core.media_keys();
            let keep_logical = input.pressed || core.wants_key_up();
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
                queued = core.physical_then_with_modifier(
                    app,
                    phys,
                    filtered_logical,
                    None,
                    input.unhandled,
                    input.logical_modifier,
                );
                return;
            }
            let Some(ev) = filtered_logical else {
                return;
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
                queued = core.physical_then_with_modifier(
                    app,
                    phys,
                    Some(ev),
                    None,
                    input.unhandled,
                    None,
                );
                return;
            }
            queued = match (input.pressed, input.repeat) {
                (true, true) => {
                    core.repeat_key(ev);
                    true
                }
                (true, false) => {
                    core.key(ev);
                    true
                }
                (false, _) => core.key_up(app, ev),
            };
        });
        (queued, mutated)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn blur_shared<S: 'static>(&mut self, state: &mut S) -> bool {
        self.with_driver(state, &mut |core, app| {
            let _ = core.set_focus(app, None, false);
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn snapshot_ime_shared(
        &mut self,
        origin: Option<(f32, f32)>,
    ) -> crate::runtime::api::shared_popup::SharedPopupIme {
        let core = self.inner.core_mut();
        let secure = core.focused_ime_is_secure();
        let area = if secure {
            None
        } else {
            core.window_ime_area().and_then(|[x, y, w, h]| {
                let (ox, oy) = origin?;
                Some([x + ox, y + oy, w, h])
            })
        };
        crate::runtime::api::shared_popup::SharedPopupIme {
            area,
            composing: core.has_visible_or_queued_ime_composition(),
            secure,
            purpose: core.ime_purpose(),
            option_as_alt: core.ime_option_as_alt(),
            text: core.ime_text(),
            reset: std::mem::take(&mut core.edit.ime_reset),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn forward_input_shared<S: 'static>(
        &mut self,
        state: &mut S,
        input: crate::runtime::api::shared_popup::SharedPopupInput,
        dismiss_on_escape: bool,
    ) -> (bool, bool) {
        use crate::runtime::Unhandled;
        use crate::runtime::api::shared_popup::SharedPopupInput;
        let mut input = Some(input);
        let mut queued = false;
        let mutated = self.with_driver(state, &mut |core, app| {
            let Some(input) = input.take() else {
                return;
            };
            match input {
                SharedPopupInput::Key { ev, repeat, ime_commit, modifier_state } => {
                    core.set_key_modifier_state(modifier_state);
                    if dismiss_on_escape && !repeat && ev.key == Key::Escape && ev.mods == Mods::default() {
                        let phys = PhysicalInput::Key {
                            key: PhysicalKeyCode::Escape,
                            mods: ev.mods,
                            pressed: true,
                            repeat: false,
                            text: None,
                            consumed_mods: Mods::default(),
                        };
                        queued = core.physical_then_with_modifier(
                            app,
                            phys,
                            Some(ev),
                            None,
                            Some(Unhandled::Close),
                            None,
                        );
                    } else {
                        core.queue_shared_key(ev, repeat, ime_commit);
                        queued = true;
                    }
                }
                SharedPopupInput::KeyUp { ev, modifier_state } => {
                    core.set_key_modifier_state(modifier_state);
                    queued = core.key_up(app, ev);
                }
                SharedPopupInput::Physical {
                    event,
                    key,
                    base,
                    logical_modifier,
                    commands,
                    dead_preedit,
                    modifier_state,
                } => {
                    core.set_key_modifier_state(modifier_state);
                    if let Some(preedit) = dead_preedit {
                        if let (Some(k), PhysicalInput::Key { key: code, .. }) = (key, &event) {
                            core.dead_key(k, Some(*code), base, *preedit);
                        } else {
                            core.ime(*preedit);
                        }
                        queued = true;
                        return;
                    }
                    let pressed = matches!(event, PhysicalInput::Key { pressed: true, .. });
                    let keep_logical = pressed || core.wants_key_up();
                    let key = key.filter(|ev| {
                        keep_logical && (core.media_keys() || !matches!(ev.key, Key::Media(_)))
                    });
                    let is_plain_escape = matches!(
                        event,
                        PhysicalInput::Key { pressed: true, repeat: false, .. }
                    ) && key
                        .as_ref()
                        .is_some_and(|k| k.key == Key::Escape && k.mods == Mods::default());
                    let unhandled = (is_plain_escape && dismiss_on_escape).then_some(Unhandled::Close);
                    queued = core.physical_then_with_commands(
                        app,
                        event,
                        key,
                        base,
                        unhandled,
                        logical_modifier,
                        commands,
                    );
                }
                SharedPopupInput::Ime(ev) => {
                    core.ime(ev);
                    queued = true;
                }
                SharedPopupInput::FinishIme { reset_ime } => {
                    core.queue_shared_finish_ime(reset_ime);
                    queued = true;
                }
                SharedPopupInput::EditCommands(commands) => {
                    core.queue_edit_commands(commands);
                    queued = true;
                }
                SharedPopupInput::Paste(content) => {
                    core.paste_content(content);
                    queued = true;
                }
            }
        });
        (queued, mutated)
    }
}
