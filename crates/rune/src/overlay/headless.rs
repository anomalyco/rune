//! Headless hosting state for overlays shared by single-window headless runs and `--desktop`.
//!
//! Keeps [`OverlayHandle`](super::OverlayHandle) connected to its [`OverlayHost`], resolves
//! overlay placement against [`VirtualDesktop`], tracks `show` / `hide` / `fade_in` / `fade_out`
//! via an explicit virtual-clock state machine, and composites fading overlays through an
//! isolated `Kind::Layer` group without modifying desktop shader compositing.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use crate::desktop::displays::VirtualDesktop;
use crate::el::Shell;
use crate::frame::host_step::draw_ui;
use crate::machine::Effects;
use crate::render::{Gpu, Instance, LayerSpec, Renderer};
use crate::runtime::{AppDriver, RuntimeCore, Waker};
use crate::tooling::Args;
use crate::window::DriverBridge;
use crate::{
    DisplayTarget, OverlayCapabilities, OverlayCreated, OverlayInput,
    OverlayLevel, OverlayPlacement, OverlaySupport,
};

use super::app::{AppOverlayDefaults, OverlayApp, OverlayDefaults, OverlayHost};
use super::presence::Presence;
use super::requests::{KeyRequest, Visibility};
use super::sizing::{DEFAULT_MAX_PHYS_DIM, ceil_logical_to_pixels, effective_bounds, local_rect_for_pointer};
use super::{Availability, Placement};

const FADE_EPS: f64 = 1e-9;
const ALPHA_EPS: f32 = 1e-4;

/// Virtual-clock visibility and alpha state of a headless overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum HeadlessOverlayPresence {
    #[default]
    Hidden,
    FadingIn { start_t: f64, duration: f64, from: f32 },
    Shown,
    FadingOut { start_t: f64, duration: f64, from: f32 },
}

/// Inputs that transition [`HeadlessOverlayPresence`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PresenceEvent {
    Show { fade: f64, t: f64 },
    Hide { fade: f64, t: f64 },
    Tick { t: f64 },
}

/// Side effects returned by [`HeadlessOverlayPresence::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresenceEffect {
    /// Entered a shown or fading-in phase from hidden/fading-out.
    Revealed,
    /// Left an interactive shown/fading-in phase (entered fading-out or hidden).
    InputStopped,
    /// Reached fully hidden (`alpha == 0.0`).
    Hidden,
}

impl HeadlessOverlayPresence {
    /// Current surface alpha in `[0.0, 1.0]` at virtual time `t` (seconds).
    pub(crate) fn alpha(self, t: f64) -> f32 {
        match self {
            Self::Hidden => 0.0,
            Self::Shown => 1.0,
            Self::FadingIn { start_t, duration, from } => {
                if !duration.is_finite() || duration <= 0.0 {
                    1.0
                } else {
                    let frac = ((t - start_t) / duration).clamp(0.0, 1.0) as f32;
                    (from + (1.0 - from) * frac).clamp(0.0, 1.0)
                }
            }
            Self::FadingOut { start_t, duration, from } => {
                if !duration.is_finite() || duration <= 0.0 {
                    0.0
                } else {
                    let frac = ((t - start_t) / duration).clamp(0.0, 1.0) as f32;
                    (from * (1.0 - frac)).clamp(0.0, 1.0)
                }
            }
        }
    }

    /// True while the overlay composites pixels (shown, fading in, or fading out).
    #[inline]
    pub(crate) fn drawing(self) -> bool {
        !matches!(self, Self::Hidden)
    }

    /// True while the overlay accepts pointer/key input (shown or fading in, never fading out).
    #[inline]
    pub(crate) fn accepts_input(self) -> bool {
        matches!(self, Self::Shown | Self::FadingIn { .. })
    }

    /// True while an alpha fade is actively advancing on the virtual clock.
    #[inline]
    pub(crate) fn fading(self) -> bool {
        matches!(self, Self::FadingIn { .. } | Self::FadingOut { .. })
    }

    /// Transitions visibility and alpha on the virtual clock and returns required host effects.
    pub(crate) fn step(&mut self, event: PresenceEvent) -> Effects<PresenceEffect> {
        let mut effects = Effects::none();
        match (*self, event) {
            (prev, PresenceEvent::Show { fade, t }) => {
                let was_accepting = prev.accepts_input();
                let from = prev.alpha(t);
                if fade.is_finite() && fade > 0.0 && from < 1.0 - ALPHA_EPS {
                    *self = Self::FadingIn { start_t: t, duration: fade, from };
                } else {
                    *self = Self::Shown;
                }
                if !was_accepting {
                    effects.push(PresenceEffect::Revealed);
                }
            }
            (Self::Hidden, PresenceEvent::Hide { .. }) => {}
            (prev, PresenceEvent::Hide { fade, t }) => {
                let was_accepting = prev.accepts_input();
                let from = prev.alpha(t);
                if was_accepting {
                    effects.push(PresenceEffect::InputStopped);
                }
                if fade.is_finite() && fade > 0.0 && from > ALPHA_EPS {
                    *self = Self::FadingOut { start_t: t, duration: fade, from };
                } else {
                    *self = Self::Hidden;
                    effects.push(PresenceEffect::Hidden);
                }
            }
            (Self::FadingIn { start_t, duration, .. }, PresenceEvent::Tick { t }) => {
                if !duration.is_finite() || duration <= 0.0 || t >= start_t + duration - FADE_EPS {
                    *self = Self::Shown;
                }
            }
            (Self::FadingOut { start_t, duration, .. }, PresenceEvent::Tick { t }) => {
                if !duration.is_finite() || duration <= 0.0 || t >= start_t + duration - FADE_EPS {
                    *self = Self::Hidden;
                    effects.push(PresenceEffect::Hidden);
                }
            }
            (Self::Hidden | Self::Shown, PresenceEvent::Tick { .. }) => {}
        }
        effects
    }
}

/// Stacking and focus changes requested while draining an overlay's handle queue.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct HeadlessOverlayChanges {
    pub(crate) front: bool,
    pub(crate) keys: bool,
    pub(crate) release_keys: bool,
}

impl OverlayHost {
    /// This overlay's key (`OverlaySpec::name`).
    #[inline]
    pub(crate) fn name(&self) -> &'static str { self.core.name }

    /// Permanently rejects an unstarted headless overlay (for example on a duplicate key).
    pub(crate) fn reject_headless(mut self, reason: String) {
        *crate::sync::lock_unpoisoned(&self.core.shared.failure) = Some(reason);
        self.core.set_availability(Availability::Unavailable);
        self.core.closed = true;
        self.core.close_tokens();
        self.core.drop_injected_pointers();
        self.app.close_updates();
        self.app.close_after_hidden();
        let _closed = self.app.close_after_presented();
    }
}

/// Live headless wrapper around [`OverlayHost`].
pub(crate) struct HeadlessOverlay {
    host: OverlayHost,
    presence: HeadlessOverlayPresence,
    virtual_t: f64,
    frame: [f32; 4],
    display_id: u32,
    created_notified: bool,
    placement_dirty: bool,
    virtual_area: Option<(f32, f32)>,
    placed: Option<Value>,
}

impl HeadlessOverlay {
    /// Builds a ready-to-place headless overlay from an [`OverlayHost`], applying `args.scene`
    /// (when `apply_scene` is true) before `setup` and the first frame.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare(
        mut host: OverlayHost,
        args: &Args,
        apply_scene: bool,
        start_shown: bool,
        virtual_area: Option<(f32, f32)>,
        scale: f32,
        dark: bool,
        wake: Waker,
    ) -> Result<Self, String> {
        if apply_scene && let Some(scene) = args.scene.as_deref() {
            host.app.apply_scene(scene)?;
        }
        *crate::sync::lock_unpoisoned(&host.core.shared.wake) = Some(wake.clone());
        let name = host.core.name;
        {
            let rt = host.app.rt_mut();
            rt.transparent = true;
            rt.headless_chrome(crate::Chrome { full_size_content: false, traffic_lights: None, drag_regions: false }, None, true);
            rt.set_window_key(Some(name));
            rt.set_system_dark(dark);
            rt.set_respect_user_font_smoothing(false);
            if let Some(mode) = args.font_smoothing {
                rt.set_font_smoothing(mode);
            }
            if let Some(bars) = args.scroll_bars {
                rt.set_system_scroll_bars(bars);
            }
            args.apply_accessibility_preferences(rt);
            if args.tree.is_some() {
                rt.commit.enable_key_warnings();
            }
            let w = host.core.at.size.0.max(1.0);
            let h = host.core.at.size.1.max(1.0);
            rt.set_viewport((w, h), scale);
        }
        host.core.dark = dark;
        let setup_shared = Arc::clone(&host.core.shared);
        let setup_waker: Waker = Arc::new(move || {
            setup_shared.request(|q| q.woken = true);
        });
        host.app.run_setup(setup_waker);

        let caps = headless_capabilities(&host.core.options);
        crate::sync::lock_unpoisoned(&host.core.shared.native).1 = caps;
        let code = super::OverlayCore::availability_code(Availability::Available);
        let prev = host.core.shared.availability.swap(code, Ordering::AcqRel);
        if prev != code {
            let _notified = host.app.notify_availability(Availability::Available);
        }

        let queued_hide = matches!(
            crate::sync::lock_unpoisoned(&host.core.shared.requests).visibility,
            Some(Visibility::Hide(_))
        );
        let initial_shown = start_shown && !queued_hide && !host.core.shared.is_closed();
        let presence = if initial_shown {
            HeadlessOverlayPresence::Shown
        } else {
            HeadlessOverlayPresence::Hidden
        };
        host.core.presence = if initial_shown {
            Presence::Shown { occluded: false }
        } else {
            Presence::Hidden { release_at: None }
        };
        let app_ref: &mut dyn OverlayApp = &mut *host.app;
        app_ref.driver(|rt, app| rt.set_live_visible(app, initial_shown));
        let mut out = Self {
            frame: [0.0, 0.0, host.core.at.size.0.max(1.0), host.core.at.size.1.max(1.0)],
            host,
            presence,
            virtual_t: 0.0,
            display_id: 1,
            created_notified: false,
            placement_dirty: true,
            virtual_area,
            placed: None,
        };
        if initial_shown || out.host.core.options.prewarm {
            out.notify_created_once();
        }
        Ok(out)
    }

    /// The overlay's key (`OverlaySpec::name`).
    #[inline] pub(crate) fn key(&self) -> &'static str { self.host.core.name }
    #[inline] pub(crate) fn rt(&self) -> &RuntimeCore { self.host.app.rt() }
    #[inline] pub(crate) fn rt_mut(&mut self) -> &mut RuntimeCore { self.host.app.rt_mut() }
    #[inline] pub(crate) fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) { self.host.app.with_driver(f); }
    #[inline] pub(crate) fn frame(&self) -> [f32; 4] { self.frame }
    #[inline] pub(crate) fn size(&self) -> (f32, f32) { (self.frame[2], self.frame[3]) }
    #[inline] pub(crate) fn placed(&self) -> Option<Value> { self.placed.clone() }
    #[inline] pub(crate) fn drawing(&self) -> bool { !self.host.core.closed && self.presence.drawing() }
    #[inline] pub(crate) fn finished(&self) -> bool { self.host.core.closed }
    #[inline] pub(crate) fn fading(&self) -> bool { !self.host.core.closed && self.presence.fading() }
    #[inline] pub(crate) fn opacity(&self) -> f32 { if self.host.core.closed { 0.0 } else { self.presence.alpha(self.virtual_t) } }

    /// Stacking level above all ordinary and `always_on_top` windows (`0` and `1`).
    #[inline]
    pub(crate) fn z_rank(&self) -> u8 {
        match self.host.core.options.level {
            OverlayLevel::Status => 2,
            OverlayLevel::AboveStatus => 3,
            OverlayLevel::AboveOverlays => 4,
        }
    }

    /// Effective click-through state for pointer routing and default `WindowPool` targeting.
    #[inline]
    pub(crate) fn click_through(&self) -> bool {
        if !self.presence.accepts_input() || self.host.core.closed {
            return true;
        }
        self.host.core.options.input.resolved(self.host.core.interactive) == OverlayInput::None
    }

    /// True when local logical window point `local` intercepts pointer input under `OverlayInput`.
    pub(crate) fn hit_local(&self, local: (f32, f32)) -> bool {
        if !self.presence.accepts_input() || self.host.core.closed {
            return false;
        }
        match self.host.core.options.input.resolved(self.host.core.interactive) {
            OverlayInput::None => false,
            OverlayInput::All | OverlayInput::Legacy => true,
            OverlayInput::Regions => {
                let rt = self.host.app.rt();
                if rt.pointer_captured() {
                    return true;
                }
                let zoom = rt.zoom().max(1e-4);
                let (vx, vy) = (local.0 / zoom, local.1 / zoom);
                rt.hit_regions()
                    .iter()
                    .any(|r| vx >= r[0] && vy >= r[1] && vx < r[2] && vy < r[3])
            }
        }
    }

    /// True when the overlay may take keyboard focus under its [`KeyPolicy`](crate::KeyPolicy).
    #[inline]
    pub(crate) fn can_key(&self) -> bool {
        !self.host.core.closed
            && self.presence.accepts_input()
            && self.host.core.options.keys.takes_keys()
    }

    #[inline] pub(crate) fn has_compositor(&self) -> bool { self.host.app.has_compositor() }
    #[inline] pub(crate) fn compositor_features(&self) -> wgpu::Features { self.host.app.compositor_features() }
    pub(crate) fn render_compositor(&mut self, args: crate::frame::compositor::CompositorArgs<'_>) -> bool { self.host.app.render_compositor(args) }
    pub(crate) fn compositor_summary(&mut self, device: &wgpu::Device) -> Option<String> { self.host.app.compositor_summary(device) }
    pub(crate) fn new_gate(&mut self, hz: f64) -> crate::motion_gate::Sampler { self.host.app.new_gate(hz) }
    pub(crate) fn gate_before(&mut self, gate: &mut crate::motion_gate::Sampler) { self.host.app.gate_before(gate); }
    pub(crate) fn gate_frame(&mut self, gate: &mut crate::motion_gate::Sampler, awake: bool) { self.host.app.gate_frame(gate, awake); }

    fn notify_created_once(&mut self) {
        if self.created_notified { return; }
        self.created_notified = true;
        if let Some(on_created) = self.host.core.on_created.as_mut() {
            let capabilities = crate::sync::lock_unpoisoned(&self.host.core.shared.native).1;
            on_created(OverlayCreated { window_number: None, capabilities });
        }
    }

    /// Resolves and applies the overlay's global logical frame on `desktop` (or `virtual_area`
    /// when `--size` overrides the virtual display for a single-window overlay run).
    pub(crate) fn resolve_frame(&mut self, desktop: &VirtualDesktop, scale: f32) {
        let pinned = (!self.placement_dirty
            && self.placed.is_some()
            && !self.host.core.options.follow_pointer
            && self.host.core.options.display == DisplayTarget::UnderPointer)
            .then_some(self.display_id);
        let project_outside = self.host.core.options.placement.is_some_and(OverlayPlacement::is_follow_pointer);
        let (display_id, origin, area, local_pointer) =
            resolve_display(desktop, &self.host.core.options.display, self.virtual_area, pinned, project_outside);
        let core = &mut self.host.core;
        let mode = core.sizing.mode;
        let mut at = Placement { size: core.canvas_size, ..core.at };
        if mode.fits_any() && !matches!(core.options.placement, Some(OverlayPlacement::FullScreen)) {
            let ((min_w, min_h), (max_w, max_h)) =
                effective_bounds(core.sizing, Some(area), scale, DEFAULT_MAX_PHYS_DIM);
            let seed_w = if mode.fits_width() { max_w } else { at.size.0.clamp(min_w, max_w) };
            let seed_h = if mode.fits_height() { max_h } else { at.size.1.clamp(min_h, max_h) };
            self.host.app.rt_mut().set_viewport((seed_w, seed_h), scale);
            let measured = self.host.app.measure_content();
            let next_w = if mode.fits_width() {
                ceil_logical_to_pixels(measured.0, scale).clamp(min_w, max_w)
            } else {
                at.size.0.clamp(min_w, max_w)
            };
            let next_h = if mode.fits_height() {
                ceil_logical_to_pixels(measured.1, scale).clamp(min_h, max_h)
            } else {
                at.size.1.clamp(min_h, max_h)
            };
            at.size = (next_w, next_h);
        }
        let local = local_rect_for_pointer(at, core.options.placement, area, mode, local_pointer);
        let frame = [origin.0 + local[0], origin.1 + local[1], local[2].max(1.0), local[3].max(1.0)];
        core.at.size = (frame[2], frame[3]);
        core.last_work_area = Some(area);
        self.display_id = display_id;
        self.frame = frame;
        self.placement_dirty = false;
        let phys_origin = ((frame[0] * scale).round() as i32, (frame[1] * scale).round() as i32);
        {
            let rt = self.host.app.rt_mut();
            rt.set_viewport((frame[2], frame[3]), scale);
            let _moved = rt.set_window_origin((frame[0], frame[1]));
            rt.set_window_pixels(Some(phys_origin));
        }
        *crate::sync::lock_unpoisoned(&core.shared.screen_transform) = Some((phys_origin, scale));
        self.placed = Some(json!({
            "t": self.virtual_t,
            "window": core.name,
            "display": display_id,
            "frame": frame,
        }));
    }

    fn apply_presence_effects(&mut self, effects: Effects<PresenceEffect>) {
        let app_ref: &mut dyn OverlayApp = &mut *self.host.app;
        for effect in effects {
            match effect {
                PresenceEffect::Revealed => {
                    app_ref.drop_after_hidden();
                    self.host.core.presence = Presence::Shown { occluded: false };
                    if !self.host.core.animate_reveal {
                        app_ref.rt_mut().settle_reveal();
                    }
                    app_ref.driver(|rt, app| rt.set_live_visible(app, true));
                    self.placement_dirty = true;
                }
                PresenceEffect::InputStopped => {
                    self.host.core.presence = Presence::Hidden { release_at: None };
                    app_ref.keys_lost();
                    app_ref.driver(|rt, app| {
                        rt.cancel_popups(app);
                        rt.cancel_file_dialogs(app);
                        rt.cancel_shares(app);
                        rt.cancel_user_presence(app);
                    });
                    app_ref.rt_mut().cancel_pointer();
                    self.host.core.drop_injected_pointers();
                }
                PresenceEffect::Hidden => {
                    self.host.core.presence = Presence::Hidden { release_at: None };
                    app_ref.driver(|rt, app| rt.set_live_visible(app, false));
                    let _ran = app_ref.run_after_hidden();
                }
            }
        }
        if self.presence.accepts_input() {
            self.notify_created_once();
        }
    }

    /// Closes this overlay permanently (matching `OverlayHandle::close`).
    pub(crate) fn close_now(&mut self) {
        if self.host.core.closed { return; }
        self.host.core.closed = true;
        self.host.core.presence = Presence::Hidden { release_at: None };
        let was_drawing = self.presence.drawing();
        self.presence = HeadlessOverlayPresence::Hidden;
        self.host.core.close_tokens();
        self.host.core.drop_injected_pointers();
        self.host.app.close_updates();
        self.host.app.close_after_hidden();
        let _closed = self.host.app.close_after_presented();
        let app_ref: &mut dyn OverlayApp = &mut *self.host.app;
        app_ref.driver(|rt, app| rt.cancel_file_dialogs(app));
        if was_drawing {
            app_ref.keys_lost();
            app_ref.rt_mut().cancel_pointer();
            app_ref.driver(|rt, app| {
                rt.cancel_popups(app);
                rt.set_live_visible(app, false);
            });
        }
    }

    /// Advances active fade transitions to virtual time `t`.
    pub(crate) fn tick_presence(&mut self, t: f64) {
        self.virtual_t = t;
        if self.host.core.closed { return; }
        let effects = self.presence.step(PresenceEvent::Tick { t });
        self.apply_presence_effects(effects);
    }

    /// True if any handle update, callback, request, or shell request is waiting to drain.
    pub(crate) fn pending(&self) -> bool {
        if self.host.core.closed { return false; }
        if self.host.core.shared.is_closed() { return true; }
        if self.host.app.has_updates() || self.host.app.has_pending_callbacks() {
            return true;
        }
        if self.host.app.rt().shell_request.is_some() {
            return true;
        }
        if !crate::sync::lock_unpoisoned(&self.host.core.shared.pointers).is_empty() {
            return true;
        }
        crate::sync::lock_unpoisoned(&self.host.core.shared.requests).has_pending()
    }

    /// Drains all queued updates, visibility/fade transitions, placement/option changes,
    /// injected pointer events, and close requests at virtual time `t`.
    pub(crate) fn drain(&mut self, desktop: &VirtualDesktop, t: f64) -> HeadlessOverlayChanges {
        self.virtual_t = t;
        let mut changes = HeadlessOverlayChanges::default();
        if self.host.core.closed { return changes; }
        if self.host.core.shared.is_closed() {
            self.close_now();
            changes.release_keys = true;
            return changes;
        }
        let _taken_hidden = self.host.app.take_after_hidden();
        let _taken_presented = self.host.app.take_after_presented();
        let _updates = self.host.app.drain_updates();

        let req = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.host.core.shared.requests));
        let tokens = {
            let mut tq = req.tokens;
            tq.take()
        };
        for reply in tokens {
            reply(None);
        }
        if let Some(input) = req.input { self.host.core.options.input = input; }
        if let Some(follow) = req.follow_pointer { self.host.core.options.follow_pointer = follow; }
        if let Some(placement) = req.placement {
            self.host.core.options.placement = placement;
            self.placement_dirty = true;
        }
        if let Some(display) = req.display {
            self.host.core.options.display = display;
            self.placement_dirty = true;
        }
        if req.refollow { self.placement_dirty = true; }
        if let Some(edge) = req.edge {
            self.host.core.at.edge = edge;
            self.placement_dirty = true;
        }
        if let Some(margin) = req.margin {
            self.host.core.at.margin = margin;
            self.placement_dirty = true;
        }
        if let Some((align, inset)) = req.align {
            self.host.core.at.align = align;
            self.host.core.at.inset = inset;
            self.placement_dirty = true;
        }
        if let Some(size) = req.size {
            self.host.core.canvas_size = size;
            self.host.core.at.size = size;
            self.placement_dirty = true;
        }
        if let Some(exclude) = req.exclude_from_capture {
            self.host.core.options.exclude_from_capture = exclude;
        }
        if let Some(allow) = req.xwayland_input {
            self.host.core.options.xwayland_input = allow;
        }
        if let Some(inhibit) = req.inhibit_idle {
            self.host.core.options.inhibit_idle = inhibit;
        }
        if let Some(inhibit) = req.inhibit_shortcuts {
            self.host.core.options.inhibit_shortcuts = inhibit;
        }
        if let Some(suspend) = req.suspend_during_file_dialog {
            self.host.core.suspend_during_file_dialog = suspend;
        }
        if let Some(outside) = req.outside { self.host.core.outside_area = outside; }
        if let Some(layer) = req.wayland_layer { self.host.core.wayland_layer.layer = layer; }
        if let Some(zone) = req.exclusive_zone { self.host.core.wayland_layer.exclusive_zone = zone; }
        if let Some(span) = req.span_edge { self.host.core.wayland_layer.span_edge = span; }
        if let Some(insets) = req.span_insets { self.host.core.wayland_layer.span_insets = insets; }
        if let Some(level) = req.macos_level { self.host.core.macos_level = Some(level); }
        if let Some(backdrop) = req.window_backdrop { self.host.core.window_backdrop = backdrop; }
        if req.woken { self.host.core.dirty = true; }

        if let Some(vis) = req.visibility {
            match vis {
                Visibility::Show(dur) => {
                    let eff = self.presence.step(PresenceEvent::Show { fade: dur.as_secs_f64(), t });
                    self.apply_presence_effects(eff);
                    changes.front = true;
                }
                Visibility::Hide(dur) => {
                    let eff = self.presence.step(PresenceEvent::Hide { fade: dur.as_secs_f64(), t });
                    self.apply_presence_effects(eff);
                    changes.release_keys = true;
                }
            }
        }
        if let Some(keys) = req.keys {
            match keys {
                KeyRequest::Take if self.can_key() => {
                    changes.front = true;
                    changes.keys = true;
                }
                KeyRequest::Release => {
                    changes.release_keys = true;
                }
                KeyRequest::Take => {}
            }
        }
        if matches!(self.host.app.rt_mut().shell_request.take(), Some(Shell::Close)) {
            let eff = self.presence.step(PresenceEvent::Hide { fade: 0.0, t });
            self.apply_presence_effects(eff);
            changes.release_keys = true;
        }
        let follows = self.host.core.options.follow_pointer
            || self.host.core.options.placement.is_some_and(OverlayPlacement::is_follow_pointer);
        if self.placement_dirty || (follows && self.presence.drawing()) {
            let scale = self.host.app.rt().window_scale();
            self.resolve_frame(desktop, scale);
        }
        self.host.core.drain_injected_pointers(&mut *self.host.app);
        changes
    }

    /// Prints this overlay's scene list (`--list-scenes`, optionally `--json`).
    pub(crate) fn print_scenes(host: &OverlayHost, as_json: bool) {
        let names = host.app.scene_names();
        if as_json {
            // Straight to stdout, with no `serde_json::Value` array built first.
            let mut out = std::io::stdout().lock();
            serde_json::to_writer(&mut out, &names).ok();
            std::io::Write::write_all(&mut out, b"\n").ok();
        } else {
            for name in names {
                println!("{name}");
            }
        }
    }
}

fn headless_capabilities(options: &crate::OverlayOptions) -> OverlayCapabilities {
    let capture = if options.exclude_from_capture { OverlaySupport::Requested } else { OverlaySupport::Unsupported };
    let keys = if options.keys.takes_keys() { OverlaySupport::Supported } else { OverlaySupport::Unsupported };
    OverlayCapabilities::placed(capture, keys, OverlaySupport::Unsupported)
}

fn resolve_display(
    desktop: &VirtualDesktop,
    target: &DisplayTarget,
    virtual_area: Option<(f32, f32)>,
    pinned: Option<u32>,
    project_outside: bool,
) -> (u32, (f32, f32), (f32, f32), Option<(f32, f32)>) {
    if let Some((w, h)) = virtual_area {
        let local_ptr = desktop.pointer.and_then(|(px, py)| {
            let (px, py) = (px as f32, py as f32);
            (project_outside || (px >= 0.0 && py >= 0.0 && px < w && py < h)).then_some((px, py))
        });
        return (desktop.primary().id, (0.0, 0.0), (w.max(1.0), h.max(1.0)), local_ptr);
    }
    let id = match target {
        DisplayTarget::Id(id) => id.virtual_id(),
        DisplayTarget::Native(id) => Some(id.virtual_id()),
        DisplayTarget::Primary | DisplayTarget::UnderPointer => None,
    };
    let bounds: Vec<_> = desktop
        .displays
        .iter()
        .map(|d| [d.frame[0], d.frame[1], d.frame[0] + d.frame[2], d.frame[1] + d.frame[3]])
        .collect();
    let primary = desktop.displays.iter().position(|d| d.primary);
    let requested = pinned
        .and_then(|pid| desktop.displays.iter().position(|d| d.id == pid))
        .or_else(|| id.and_then(|id| desktop.displays.iter().position(|d| i64::from(d.id) == id)));
    let pointer = desktop.pointer.filter(|_| pinned.is_none() && *target == DisplayTarget::UnderPointer);
    let idx = super::options::choose_display(&bounds, primary, requested, pointer).unwrap_or(0);
    let d = &desktop.displays[idx];
    let local_ptr = desktop.pointer.and_then(|(px, py)| {
        let inside = px >= d.frame[0]
            && py >= d.frame[1]
            && px < d.frame[0] + d.frame[2]
            && py < d.frame[1] + d.frame[3];
        (project_outside || inside).then_some(((px - d.frame[0]) as f32, (py - d.frame[1]) as f32))
    });
    (
        d.id,
        (d.frame[0] as f32, d.frame[1] as f32),
        (d.frame[2] as f32, d.frame[3] as f32),
        local_ptr,
    )
}

/// Captures app-level defaults for materializing `AppHandle::overlay` builders inside headless runs.
pub(crate) fn overlay_defaults_from_app<S: 'static>(app: &crate::app::App<S>) -> OverlayDefaults {
    OverlayDefaults::from_spec(
        &app.spec,
        AppOverlayDefaults {
            font_smoothing: app.runtime.font_smoothing,
            wheel_glide: app.runtime.wheel_glide,
            wheel_curve: app.runtime.wheel_curve,
            wheel_line: app.runtime.wheel_line,
            trackpad_momentum: app.runtime.trackpad_momentum,
            in_window_popup_menus: app.runtime.in_window_popup_menus,
        },
        app.runtime.emoji_family.clone(),
        app.prewarm_effects,
        app.gpu_loss_latch.clone(),
    )
    .with_prewarm_shaders(app.prewarm_shaders.clone())
}

/// Draws `rt`'s UI into `target`, wrapping the frame in an isolated `Kind::Layer` group when
/// `0.0 < opacity < 1.0` so whole-overlay `fade_in`/`fade_out` interpolates smoothly without
/// bleeding overlapping children or changing desktop shader compositing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_ui_faded(
    renderer: &mut Renderer,
    gpu: &Gpu,
    encoder: &mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    clear: [f32; 4],
    opacity: f32,
) {
    if opacity >= 1.0 - ALPHA_EPS {
        draw_ui(renderer, gpu, encoder, target, rt, size, clear);
        return;
    }
    renderer.set_fade_stops(rt.fade_stops());
    if opacity <= ALPHA_EPS || rt.instances.is_empty() {
        renderer.set_element_shaders(&[]);
        renderer.set_layer_masks(&[]);
        renderer.set_layer_motion_blurs(&[]);
        renderer.set_layer_scroll_fade_blurs(&[]);
        renderer.set_layer_drop_shadows(&[]);
        renderer.set_backdrop_filters(&[]);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &[], size);
        renderer.draw(encoder, target, clear);
        return;
    }
    let bounds = [0.0, 0.0, size.0 as f32, size.1 as f32];
    let mut wrapped = Vec::with_capacity(rt.instances.len() + 2);
    wrapped.push(Instance::begin_layer(
        bounds,
        bounds,
        LayerSpec { opacity: opacity.clamp(0.0, 1.0), ..LayerSpec::default() },
    ));
    wrapped.extend_from_slice(&rt.instances);
    wrapped.push(Instance::end_layer());
    if rt.element_shaders().is_empty() {
        renderer.set_element_shaders(&[]);
    } else {
        let shifted: Vec<_> = rt.element_shaders().iter().cloned().map(|mut s| { s.layer_instance = s.layer_instance.saturating_add(1); s }).collect();
        renderer.set_element_shaders(&shifted);
    }
    if rt.layer_masks().is_empty() {
        renderer.set_layer_masks(&[]);
    } else {
        let shifted: Vec<_> = rt.layer_masks().iter().cloned().map(|mut m| { m.layer_instance = m.layer_instance.saturating_add(1); m }).collect();
        renderer.set_layer_masks(&shifted);
    }
    if rt.layer_motion_blurs().is_empty() {
        renderer.set_layer_motion_blurs(&[]);
    } else {
        let shifted: Vec<_> = rt.layer_motion_blurs().iter().cloned().map(|mut m| { m.layer_instance = m.layer_instance.saturating_add(1); m }).collect();
        renderer.set_layer_motion_blurs(&shifted);
    }
    if rt.layer_scroll_fade_blurs().is_empty() {
        renderer.set_layer_scroll_fade_blurs(&[]);
    } else {
        let shifted: Vec<_> = rt.layer_scroll_fade_blurs().iter().cloned().map(|mut m| { m.shift_instances_from(0, 1); m }).collect();
        renderer.set_layer_scroll_fade_blurs(&shifted);
    }
    if rt.layer_drop_shadows().is_empty() {
        renderer.set_layer_drop_shadows(&[]);
    } else {
        let shifted: Vec<_> = rt.layer_drop_shadows().iter().cloned().map(|mut d| { d.shift_instances_from(0, 1); d }).collect();
        renderer.set_layer_drop_shadows(&shifted);
    }
    if rt.backdrop_filters().is_empty() {
        renderer.set_backdrop_filters(&[]);
    } else {
        let shifted: Vec<_> = rt.backdrop_filters().iter().copied().map(|mut f| { f.instance = f.instance.saturating_add(1); f }).collect();
        renderer.set_backdrop_filters(&shifted);
    }
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &wrapped, size);
    renderer.draw(encoder, target, clear);
}