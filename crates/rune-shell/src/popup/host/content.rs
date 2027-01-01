//! Retained per-popup `El` subtree container ([`PopupContent`]) and public content/render helpers
//! on [`PopupHost`].

use std::cell::RefCell;

use crate::el::Shell;
use crate::input::host_events::WheelInput;
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::{Cx, El, KeyModifierState, Mods, PointerButton, Runtime, TouchPhase};

use super::super::actions::{
    ContentSource, InteractivePopupBuilder, PopupActionSender, PopupBuilder, PopupContext,
};
use super::super::placement::sanitize_scale_factor;
use super::super::types::{PopupAnchorRect, PopupFallbackReason, PopupId, PopupOutcome, PopupSpec};
use super::motion::PopupMotionState;
use super::runtime::{
    PopupKeyDispatch, PopupRuntimeOps, TypedPopupRuntime, configure_child_runtime,
    render_popup_view,
};
use super::{PendingFrameWait, PopupHost, PresentOutcome};

/// Explicit dirty phase for a popup's retained `El` subtree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ContentDirty {
    /// Layout, paint, and GPU surface commit are all up to date.
    Clean,
    /// `Runtime::frame` already produced fresh paint instances (from interactive input or a
    /// prior deferred present); upload/present to GPU without forcing a redundant view rebuild.
    NeedsPresent,
    /// Content source, theme, blend mode, scale, rect, or explicit invalidation requires a view /
    /// layout pass before GPU presentation.
    NeedsRebuild,
}

/// Per-popup retained [`Runtime`] preserving layout nodes, glyph atlas entries, and decoded image
/// caches across resizes, interactive events, and repaints without exposing raw OS handles.
#[doc(hidden)] pub struct PopupContent {
    pub(super) inner: Box<dyn PopupRuntimeOps>,
    pub(super) last_rect: Option<PopupAnchorRect>,
    pub(super) last_scale: f32,
    pub(super) last_dark: bool,
    pub(super) last_srgb: bool,
    pub(super) dirty: ContentDirty,
    pub(super) motion: PopupMotionState,
    pub(super) last_clock: Option<Instant>,
    pub(super) autofocus_applied: bool,
    pub(super) clipboard: crate::clipboard::Client,
    pub(super) a11y: super::a11y::PopupA11y,
    pub(super) drop_target: super::drop_target::PopupDropState,
}

impl PopupContent {
    #[doc(hidden)] pub fn new_context(
        sender: PopupActionSender,
        initial_size: (f32, f32),
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
    ) -> Self {
        let scale = sanitize_scale_factor(scale_factor);
        let size = (initial_size.0.max(1.0), initial_size.1.max(1.0));
        let state = PopupContext {
            rect: PopupAnchorRect::new(0.0, 0.0, size.0, size.1),
            scale_factor: scale,
            sender,
            source: ContentSource::Empty,
        };
        let rt = configure_child_runtime(
            state,
            render_popup_view,
            size,
            scale,
            system_dark,
            srgb_blend,
        );
        Self::from_runtime(rt, scale, system_dark, srgb_blend)
    }

    #[doc(hidden)] pub fn new_stateful<S: 'static>(
        state: S,
        view: fn(&S, &mut Cx<S>) -> El,
        initial_size: (f32, f32),
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
    ) -> Self {
        let scale = sanitize_scale_factor(scale_factor);
        let size = (initial_size.0.max(1.0), initial_size.1.max(1.0));
        let rt = configure_child_runtime(state, view, size, scale, system_dark, srgb_blend);
        Self::from_runtime(rt, scale, system_dark, srgb_blend)
    }

    fn from_runtime<S: 'static>(
        rt: Runtime<S>,
        scale: f32,
        system_dark: bool,
        srgb_blend: bool,
    ) -> Self {
        Self {
            inner: Box::new(TypedPopupRuntime { rt }),
            last_rect: None,
            last_scale: scale,
            last_dark: system_dark,
            last_srgb: srgb_blend,
            dirty: ContentDirty::NeedsRebuild,
            motion: PopupMotionState::Idle,
            last_clock: None,
            autofocus_applied: false,
            clipboard: crate::clipboard::Client::default(),
            a11y: super::a11y::PopupA11y::default(),
            drop_target: super::drop_target::PopupDropState::default(),
        }
    }

    #[doc(hidden)] pub fn set_context_source(&mut self, source: ContentSource) -> bool {
        if self.inner.set_context_source(source) {
            self.dirty = ContentDirty::NeedsRebuild;
            self.autofocus_applied = false;
            true
        } else {
            false
        }
    }

    fn apply_initial_autofocus(&mut self) -> bool {
        if !self.autofocus_applied && self.inner.focus_autofocus() {
            self.autofocus_applied = true;
            let _ = self.inner.frame_after_gap(0.0);
            true
        } else {
            false
        }
    }

    #[doc(hidden)] pub fn motion_is_due(&self, now: Instant) -> bool {
        self.motion.is_due(now)
    }

    #[doc(hidden)] pub fn next_motion_delay(&self, now: Instant, frame_pending: bool) -> Option<f64> {
        self.motion.next_delay(now, frame_pending)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn motion_state(&self) -> PopupMotionState {
        self.motion
    }

    #[doc(hidden)] pub fn update_state<S: 'static>(&mut self, f: impl FnOnce(&mut S)) -> bool {
        let Some(state) = self.inner.state_any_mut().and_then(|a| a.downcast_mut::<S>()) else {
            return false;
        };
        f(state);
        self.inner.invalidate();
        self.dirty = ContentDirty::NeedsRebuild;
        true
    }

    #[doc(hidden)] pub fn mark_dirty(&mut self) {
        if self.inner.should_invalidate_on_redraw() {
            self.inner.invalidate();
        }
        self.dirty = ContentDirty::NeedsRebuild;
    }

    /// Re-queues presentation after a transient deferred miss without forcing a view rebuild.
    #[doc(hidden)] pub fn mark_deferred_dirty(&mut self) {
        if self.dirty == ContentDirty::Clean {
            self.dirty = ContentDirty::NeedsPresent;
        }
    }

    #[doc(hidden)] pub fn sync_system_dark(&mut self, dark: bool) {
        self.inner.set_system_dark(dark);
        self.last_dark = dark;
        self.dirty = ContentDirty::NeedsRebuild;
    }

    #[doc(hidden)] pub fn sync_srgb_blend(&mut self, enabled: bool) {
        self.inner.set_srgb_blend(enabled);
        self.last_srgb = enabled;
        self.dirty = ContentDirty::NeedsRebuild;
    }

    #[doc(hidden)] pub const fn is_dirty(&self) -> bool {
        !matches!(self.dirty, ContentDirty::Clean)
    }

    /// Runs the retained layout pass before hit-testing if the tree has not yet been built or was
    /// invalidated since the last frame.
    #[doc(hidden)] pub fn ensure_laid_out(
        &mut self,
        rect: PopupAnchorRect,
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
        now: Instant,
    ) {
        if self.inner.is_shared() {
            return;
        }
        self.sync_idle_clock(now);
        let scale = sanitize_scale_factor(scale_factor);
        let env_changed = self.last_rect != Some(rect)
            || (self.last_scale - scale).abs() > f32::EPSILON
            || self.last_dark != system_dark
            || self.last_srgb != srgb_blend;
        if self.dirty == ContentDirty::NeedsRebuild || env_changed {
            self.step_frame(rect, scale, system_dark, srgb_blend, true, now);
        }
    }

    /// Steps queued input handlers and promotes `Clean -> NeedsPresent` only when paint output
    /// changed (`paint_count()`), avoiding idle GPU repaints on no-op pointer motion.
    #[doc(hidden)] pub fn flush_input(
        &mut self,
        rect: PopupAnchorRect,
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
        now: Instant,
    ) {
        if self.inner.is_shared() {
            return;
        }
        let scale = sanitize_scale_factor(scale_factor);
        self.step_frame(rect, scale, system_dark, srgb_blend, false, now);
    }

    fn step_frame(
        &mut self,
        rect: PopupAnchorRect,
        scale: f32,
        system_dark: bool,
        srgb_blend: bool,
        force_present: bool,
        now: Instant,
    ) {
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
        if was_rebuild || env_changed {
            self.inner.sync_context_rect_scale(rect, scale);
        }
        let before = self.inner.paint_count();
        if matches!(self.motion, PopupMotionState::Idle) {
            self.sync_idle_clock(now);
        }
        let gap = self.motion.gap_for_frame(now);
        let _ = self.inner.frame_after_gap(gap);
        let _ = self.apply_initial_autofocus();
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
    }

    /// Runs the retained layout and paint pass when needed right before GPU buffer upload.
    /// Invoked strictly outside any Wayland controller `RefCell` borrow.
    #[doc(hidden)] pub fn prepare(
        &mut self,
        rect: PopupAnchorRect,
        scale_factor: f32,
        system_dark: bool,
        srgb_blend: bool,
        now: Instant,
    ) {
        if self.inner.is_shared() {
            return;
        }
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
        if needs_rebuild {
            self.inner.sync_context_rect_scale(rect, scale);
        }
        let mut stepped = false;
        if needs_frame {
            if matches!(self.motion, PopupMotionState::Idle) {
                self.sync_idle_clock(now);
            }
            let gap = self.motion.gap_for_frame(now);
            let _ = self.inner.frame_after_gap(gap);
            stepped = true;
        }
        if self.apply_initial_autofocus() {
            stepped = true;
        }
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
    }

    /// Advances the child runtime's logical clock to `now` while quiescent (`Idle` or `Waiting`)
    /// so input timestamps (multi-click runs, hover delays, and gesture velocity trackers) measure
    /// real elapsed time without jumping freshly started animations across idle time.
    #[doc(hidden)] pub fn sync_idle_clock(&mut self, now: Instant) {
        match &mut self.motion {
            PopupMotionState::Idle => {
                if let Some(prev) = self.last_clock {
                    let dt = now.saturating_duration_since(prev).as_secs_f64();
                    if dt.is_finite() && dt > 0.0 {
                        self.inner.core_mut().clock += dt;
                    }
                }
                self.last_clock = Some(now);
            }
            PopupMotionState::Waiting { last, .. } => {
                let dt = now.saturating_duration_since(*last).as_secs_f64();
                if dt.is_finite() && dt > 0.0 {
                    self.inner.core_mut().clock += dt;
                    *last = now;
                }
                self.last_clock = Some(now);
            }
            PopupMotionState::Running { .. } => {}
        }
    }

    #[doc(hidden)] pub fn window_focus(&mut self, focused: bool) {
        self.inner.window_focus(focused);
    }

    #[doc(hidden)] pub fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        self.inner.pointer_move(x, y)
    }

    #[doc(hidden)] pub fn pointer_leave(&mut self) {
        self.inner.pointer_leave();
    }

    #[doc(hidden)] pub fn cancel_pointer(&mut self) {
        self.inner.core_mut().cancel_pointer();
    }

    #[doc(hidden)] pub fn pointer_button(
        &mut self,
        x: f32,
        y: f32,
        button: PointerButton,
        pressed: bool,
    ) -> bool {
        self.inner.pointer_button(x, y, button, pressed)
    }

    #[doc(hidden)] pub fn pointer_wheel(&mut self, x: f32, y: f32, wheel: WheelInput) -> bool {
        self.inner.pointer_wheel(x, y, wheel)
    }

    #[doc(hidden)] pub fn touch(
        &mut self,
        touch_id: u64,
        phase: TouchPhase,
        x: f32,
        y: f32,
    ) -> bool {
        self.inner.touch(touch_id, phase, x, y)
    }

    #[doc(hidden)] pub fn set_modifiers(&mut self, mods: Mods, state: KeyModifierState) -> bool {
        self.inner.set_modifiers(mods, state)
    }

    #[doc(hidden)] pub fn keyboard_key(&mut self, input: PopupKeyDispatch) -> bool {
        self.inner.keyboard_key(input)
    }

    #[doc(hidden)] pub fn take_shell_close(&mut self) -> bool {
        matches!(
            self.inner.core_mut().shell_request.take(),
            Some(Shell::Close)
        )
    }

    #[doc(hidden)] pub fn take_user_close_request(&mut self) -> bool {
        self.inner.core_mut().take_user_close_request()
    }

    pub(super) fn connect_clipboard(&mut self, wake: crate::Waker) {
        self.clipboard.connect(wake);
    }

    pub(super) fn use_memory_clipboard(&mut self, clipboard: &crate::clipboard::MemoryClipboard) {
        #[cfg(any(not(target_arch = "wasm32"), test, feature = "test-hooks"))]
        self.clipboard.use_memory(clipboard);
        #[cfg(all(target_arch = "wasm32", not(any(test, feature = "test-hooks"))))]
        self.inner.core_mut().use_clipboard(clipboard);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn read_clipboard_for_test(&self) {
        self.clipboard.read_core(self.inner.core());
    }

    pub(super) fn has_pending_input(&self) -> bool {
        self.inner.has_pending_input()
    }

    pub(super) fn flush_clipboard(&mut self) {
        let had_pending = self.inner.has_pending_input();
        self.clipboard.flush_core(self.inner.core_mut());
        if !had_pending && self.inner.has_pending_input() {
            self.mark_deferred_dirty();
        }
    }

    pub(super) fn receive_clipboard(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        if self.inner.core_mut().primary_selection_wanted() {
            self.inner.serve_primary();
            self.clipboard.flush_core(self.inner.core_mut());
        }
        self.clipboard.receive_core(self.inner.core_mut())
    }

    pub(super) fn a11y_and_core_mut(
        &mut self,
    ) -> (&mut super::a11y::PopupA11y, &mut RuntimeCore) {
        (&mut self.a11y, self.inner.core_mut())
    }

    pub(super) fn detach_a11y(&mut self) {
        self.a11y.detach(self.inner.core_mut());
    }

    #[doc(hidden)] pub fn core_mut(&mut self) -> &mut RuntimeCore {
        self.inner.core_mut()
    }

    #[doc(hidden)] pub fn core(&self) -> &RuntimeCore {
        self.inner.core()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn window_focused(&self) -> bool {
        self.inner.window_focused()
    }
}

impl PopupHost {
    fn install_context_source(&mut self, id: PopupId, source: ContentSource) -> bool {
        if !self.entries.get(&id).is_some_and(|e| e.state.is_open()) {
            return false;
        }
        self.ensure_context_runtime(id);
        let sender = self.ensure_action_queue().sender(id);
        let (dark, srgb, mult) = (self.system_dark, self.srgb_blend, self.trackpad_scroll_multiplier);
        let default_scale = self.scale_factor;
        let bleed = self.effective_shadow_insets(id);
        let clipboard = &self.clipboard;
        let Some(entry) = self.entries.get_mut(&id) else {
            return false;
        };
        let scale = entry.effective_scale(default_scale);
        let size = entry.surface_size(bleed);
        let slot = entry.content.get_or_insert_with(|| {
            let mut content = PopupContent::new_context(sender, size, scale, dark, srgb);
            content.core_mut().set_trackpad_scroll_multiplier(mult);
            clipboard.configure(&mut content);
            Box::new(content)
        });
        let _ = slot.set_context_source(source);
        entry.frame_wait.on_new_work();
        self.reset_frame_retry();
        true
    }

    fn ensure_context_runtime(&mut self, id: PopupId) {
        let is_non_context = self
            .entries
            .get_mut(&id)
            .filter(|e| e.state.is_open())
            .and_then(|e| e.content.as_deref_mut())
            .is_some_and(|c| {
                c.inner
                    .state_any_mut()
                    .and_then(|a| a.downcast_mut::<PopupContext>())
                    .is_none()
            });
        if !is_non_context {
            return;
        }
        let sender = self.ensure_action_queue().sender(id);
        let (dark, srgb, mult) = (self.system_dark, self.srgb_blend, self.trackpad_scroll_multiplier);
        let default_scale = self.scale_factor;
        let bleed = self.effective_shadow_insets(id);
        let clipboard = &self.clipboard;
        if let Some(entry) = self.entries.get_mut(&id) {
            let scale = entry.effective_scale(default_scale);
            let size = entry.surface_size(bleed);
            let mut content = PopupContent::new_context(sender, size, scale, dark, srgb);
            content.core_mut().set_trackpad_scroll_multiplier(mult);
            clipboard.configure(&mut content);
            entry.content = Some(Box::new(content));
        }
    }

    /// Updates the dark/light system appearance forwarded to popup [`Env`](crate::Env) instances
    /// (defaults to `true`, matching [`Env::default`]; call this to match a light parent window).
    pub fn set_system_dark(&mut self, dark: bool) {
        if self.system_dark == dark {
            return;
        }
        self.system_dark = dark;
        for entry in self.entries.values_mut() {
            if let Some(content) = entry.content.as_deref_mut() {
                content.sync_system_dark(dark);
                entry.frame_wait.on_new_work();
            }
        }
        self.reset_frame_retry();
    }

    /// Updates whether popup surfaces blend in gamma-encoded sRGB space (defaults to `true`,
    /// matching Rune's default `App` windows; call with `false` for linear-light parent windows).
    pub fn set_srgb_blend(&mut self, enabled: bool) {
        if self.srgb_blend == enabled {
            return;
        }
        self.srgb_blend = enabled;
        for entry in self.entries.values_mut() {
            if let Some(content) = entry.content.as_deref_mut() {
                content.sync_srgb_blend(enabled);
                entry.frame_wait.on_new_work();
            }
        }
        self.reset_frame_retry();
    }

    /// Opens an anchored popup described by `spec` and attaches a retained `El` view builder
    /// invoked with `(configured_rect, scale_factor)` on configure, resize, rescale, and redraw.
    ///
    /// Interactive handlers inside the subtree may take `&mut PopupContext` directly or use
    /// zero-downcast [`PopupActionSender`] handlers (`Self::action_sender` /
    /// [`Self::open_interactive`]). For rich local per-popup state `S`, prefer
    /// [`Self::open_stateful`].
    pub fn open_with(
        &mut self,
        spec: &PopupSpec,
        builder: impl FnMut(PopupAnchorRect, f32) -> El + 'static,
    ) -> PopupOutcome {
        let outcome = self.open(spec);
        if let PopupOutcome::Native(handle) = outcome {
            let _ = self.set_content_builder(handle.id(), builder);
        }
        outcome
    }

    /// Opens an anchored popup with an interactive view builder receiving `&PopupContext` (popup
    /// id, configured logical rect, authoritative scale factor, and [`PopupActionSender`]).
    pub fn open_interactive(
        &mut self,
        spec: &PopupSpec,
        builder: impl FnMut(&PopupContext) -> El + 'static,
    ) -> PopupOutcome {
        let outcome = self.open(spec);
        if let PopupOutcome::Native(handle) = outcome {
            let _ = self.set_interactive_builder(handle.id(), builder);
        }
        outcome
    }

    /// Opens an anchored popup backed by its own strongly typed state `S` and `view` function,
    /// handed a [`PopupActionSender`] to emit semantic actions drained by [`Self::drain_actions`].
    ///
    /// Handlers (`.on_press(|s: &mut S| ...)`, `.on_key(|s: &mut S, ev, tx| ...)`,
    /// `.on_hover_change(...)`, `.on_wheel(...)`) bind directly to `S` at compile time with zero
    /// risk of a state-type mismatch panic.
    pub fn open_stateful<S: 'static>(
        &mut self,
        spec: &PopupSpec,
        make_state: impl FnOnce(PopupActionSender) -> S,
        view: fn(&S, &mut Cx<S>) -> El,
    ) -> PopupOutcome {
        let outcome = self.open(spec);
        if let PopupOutcome::Native(handle) = outcome {
            let id = handle.id();
            let sender = self.ensure_action_queue().sender(id);
            let state = make_state(sender);
            let (dark, srgb, mult) = (self.system_dark, self.srgb_blend, self.trackpad_scroll_multiplier);
            let default_scale = self.scale_factor;
            let bleed = self.effective_shadow_insets(id);
            let clipboard = &self.clipboard;
            if let Some(entry) = self.entries.get_mut(&id) {
                let scale = entry.effective_scale(default_scale);
                let size = entry.surface_size(bleed);
                let mut content =
                    PopupContent::new_stateful(state, view, size, scale, dark, srgb);
                content.core_mut().set_trackpad_scroll_multiplier(mult);
                clipboard.configure(&mut content);
                entry.content = Some(Box::new(content));
                entry.frame_wait.on_new_work();
            }
            self.reset_frame_retry();
        }
        outcome
    }

    /// Safely mutates a stateful popup's `S` value and marks it dirty. Returns `false` (never
    /// panics) if `id` is not open or holds a different state type.
    pub fn update_popup_state<S: 'static>(&mut self, id: PopupId, f: impl FnOnce(&mut S)) -> bool {
        let Some(entry) = self.entries.get_mut(&id).filter(|e| e.state.is_open()) else {
            return false;
        };
        let Some(content) = entry.content.as_deref_mut() else {
            return false;
        };
        if !content.update_state(f) {
            return false;
        }
        entry.frame_wait.on_new_work();
        self.reset_frame_retry();
        true
    }

    /// Replaces the retained [`El`] subtree rendered into `id`'s native popup surface and marks it
    /// dirty. Calling this on a popup opened with [`Self::open_stateful`] drops and clears its
    /// prior typed `S` runtime state. Returns `false` if `id` is not open.
    pub fn set_content(&mut self, id: PopupId, content: El) -> bool {
        self.install_context_source(id, ContentSource::Static(content))
    }

    /// Installs or replaces a retained `(rect, scale) -> El` view builder for `id` and marks it
    /// dirty. Calling this on a popup opened with [`Self::open_stateful`] drops and clears its
    /// prior typed `S` runtime state. Returns `false` if `id` is not open.
    pub fn set_content_builder(
        &mut self,
        id: PopupId,
        builder: impl FnMut(PopupAnchorRect, f32) -> El + 'static,
    ) -> bool {
        let boxed: PopupBuilder = Box::new(builder);
        self.install_context_source(id, ContentSource::Builder(RefCell::new(boxed)))
    }

    /// Installs or replaces an interactive `&PopupContext -> El` view builder for `id` and marks
    /// it dirty. Calling this on a popup opened with [`Self::open_stateful`] drops and clears its
    /// prior typed `S` runtime state. Returns `false` if `id` is not open.
    pub fn set_interactive_builder(
        &mut self,
        id: PopupId,
        builder: impl FnMut(&PopupContext) -> El + 'static,
    ) -> bool {
        let boxed: InteractivePopupBuilder = Box::new(builder);
        self.install_context_source(id, ContentSource::Interactive(RefCell::new(boxed)))
    }

    /// Marks `id`'s retained content dirty so the next [`Self::poll_events`] or
    /// [`Self::render_popup`] re-evaluates its builder and commits a fresh buffer.
    pub fn request_redraw(&mut self, id: PopupId) -> bool {
        let Some(entry) = self.entries.get_mut(&id).filter(|e| e.state.is_open()) else {
            return false;
        };
        if let Some(content) = entry.content.as_deref_mut() {
            content.mark_dirty();
        }
        entry.frame_wait.on_new_work();
        self.reset_frame_retry();
        true
    }

    /// Synchronously renders and commits a fresh buffer for an already-mapped popup `id`.
    pub fn render_popup(&mut self, id: PopupId) -> Result<(), PopupFallbackReason> {
        let Some((rect, scale)) = self.entries.get(&id).and_then(|e| {
            e.state.is_mapped().then(|| {
                let rect = e.state.rect()?;
                Some((rect, e.effective_scale(self.scale_factor)))
            })?
        }) else {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        };
        let now = self.clock.now();
        match self.present_mapped_surface(id, rect, scale, now) {
            Ok(
                PresentOutcome::Presented
                | PresentOutcome::Deferred
                | PresentOutcome::DeferredForFrameCallback,
            ) => Ok(()),
            Err(reason) => {
                self.fail_popup_surface(id, reason);
                Err(reason)
            }
        }
    }

    /// True when at least one popup has an uncommitted configure or dirty retained content
    /// awaiting presentation (whether gated on `wl_surface.frame` or waiting for an acquire-miss
    /// retry via [`Self::next_retry_deadline`]).
    pub fn has_pending_frames(&self) -> bool {
        self.order.iter().any(|id| {
            self.entries.get(id).is_some_and(|e| {
                matches!(
                    e.state,
                    super::super::machine::PopupState::PendingCommit { .. }
                ) || (e.state.is_mapped()
                    && e.content.as_deref().is_some_and(PopupContent::is_dirty))
            })
        })
    }

    /// True when at least one popup has a pending frame *without* an armed `wl_surface.frame`
    /// callback (so a timer wake via [`Self::next_retry_deadline`] / [`Self::schedule_retry_wake`]
    /// is needed instead of waiting for `wl_callback.done`).
    pub fn has_retryable_frames(&self) -> bool {
        self.order.iter().any(|id| {
            self.entries.get(id).is_some_and(|e| {
                let waiting_on_cb = e.frame_wait == PendingFrameWait::AwaitingFrameCallback
                    && self.backend.as_ref().is_frame_pending(*id);
                !waiting_on_cb
                    && (matches!(
                        e.state,
                        super::super::machine::PopupState::PendingCommit { .. }
                    ) || (e.state.is_mapped()
                        && e.content.as_deref().is_some_and(PopupContent::is_dirty)))
            })
        })
    }

    /// Delay in seconds until the earliest mapped popup needs its next animation or timed-wake
    /// frame, or `None` when all popups are idle, in acquire-miss retry backoff/exhaustion, or
    /// paced by an in-flight Wayland `wl_surface.frame` callback.
    pub fn next_motion_delay(&self) -> Option<f64> {
        let now = self.clock.now();
        let mut earliest: Option<f64> = None;
        for &id in &self.order {
            let Some(entry) = self.entries.get(&id) else {
                continue;
            };
            if !entry.state.is_mapped() || entry.frame_wait == PendingFrameWait::AcquireRetry {
                continue;
            }
            let Some(content) = entry.content.as_deref() else {
                continue;
            };
            if content.is_dirty() && !matches!(self.retry, super::super::retry::FrameRetryState::Idle) {
                continue;
            }
            let frame_pending = self.backend.as_ref().is_frame_pending(id);
            if let Some(delay) = content.next_motion_delay(now, frame_pending) {
                earliest = Some(match earliest {
                    Some(cur) => cur.min(delay),
                    None => delay,
                });
            }
        }
        earliest
    }
}
