//! Headless hosting state for overlays shared by single-window headless runs and `--desktop`.
//!
//! Keeps [`OverlayHandle`](super::OverlayHandle) connected to its [`OverlayHost`], resolves
//! overlay placement against [`HeadlessDesktop`], tracks `show` / `hide` / `fade_in` / `fade_out`
//! via an explicit virtual-clock state machine, and composites fading overlays through an
//! isolated `Kind::Layer` group without modifying desktop shader compositing.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_json::{Value, json};

use crate::app::{Args, Chrome};
use crate::el::Shell;
use crate::machine::Effects;
use crate::runtime::{AppDriver, RuntimeCore, Waker};
use crate::window::DriverBridge;
use crate::{
    DisplayTarget, OverlayCapabilities, OverlayCreated, OverlayInput,
    OverlayLevel, OverlayPlacement, OverlaySupport,
};

use super::app::{AppOverlayDefaults, OverlayApp, OverlayDefaults, OverlayHost};
use super::options::{clamp_f32, sanitize_coord, sanitize_dim};
use super::presence::Presence;
use super::requests::{KeyRequest, Visibility};
use super::sizing::{
    DEFAULT_MAX_PHYS_DIM, ceil_logical_to_pixels, effective_bounds,
    local_rect_for_pointer_with_policy_and_insets,
};
use super::{Availability, Placement};

#[path = "headless/draw.rs"]
mod draw;
#[doc(hidden)] pub use draw::draw_ui_faded;

const FADE_EPS: f64 = 1e-9;
const ALPHA_EPS: f32 = 1e-4;

/// Geometry of one virtual display exposed to headless overlay placement.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct HeadlessDisplay {
    #[doc(hidden)] pub id: u32,
    #[doc(hidden)] pub frame: [f64; 4],
    #[doc(hidden)] pub primary: bool,
}

/// Read-only view of a virtual desktop's displays and pointer, implemented by
/// `crate::desktop::displays::VirtualDesktop` inside `crate::tooling`.
#[doc(hidden)] pub trait HeadlessDesktop {
    fn display_count(&self) -> usize;
    fn display_at(&self, idx: usize) -> HeadlessDisplay;
    fn primary_display_id(&self) -> u32;
    fn pointer(&self) -> Option<(f64, f64)>;
}

/// Virtual-clock visibility and alpha state of a headless overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum HeadlessOverlayPresence {
    #[default]
    Hidden,
    FadingIn { start_t: f64, duration: f64, from: f32 },
    Shown,
    FadingOut { start_t: f64, duration: f64, from: f32 },
}

/// Inputs that transition [`HeadlessOverlayPresence`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum PresenceEvent {
    Show { fade: f64, t: f64 },
    Hide { fade: f64, t: f64 },
    Tick { t: f64 },
}

/// Side effects returned by [`HeadlessOverlayPresence::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PresenceEffect {
    /// Entered a shown or fading-in phase from hidden/fading-out.
    Revealed,
    /// Left an interactive shown/fading-in phase (entered fading-out or hidden).
    InputStopped,
    /// Reached fully hidden (`alpha == 0.0`).
    Hidden,
}

impl HeadlessOverlayPresence {
    /// Current surface alpha in `[0.0, 1.0]` at virtual time `t` (seconds).
    #[doc(hidden)] pub fn alpha(self, t: f64) -> f32 {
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
    #[doc(hidden)] pub fn drawing(self) -> bool {
        !matches!(self, Self::Hidden)
    }

    /// True while the overlay accepts pointer/key input (shown or fading in, never fading out).
    #[inline]
    #[doc(hidden)] pub fn accepts_input(self) -> bool {
        matches!(self, Self::Shown | Self::FadingIn { .. })
    }

    /// True while an alpha fade is actively advancing on the virtual clock.
    #[inline]
    #[doc(hidden)] pub fn fading(self) -> bool {
        matches!(self, Self::FadingIn { .. } | Self::FadingOut { .. })
    }

    /// Transitions visibility and alpha on the virtual clock and returns required host effects.
    #[doc(hidden)] pub fn step(&mut self, event: PresenceEvent) -> Effects<PresenceEffect> {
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
#[doc(hidden)] pub struct HeadlessOverlayChanges {
    #[doc(hidden)] pub front: bool,
    #[doc(hidden)] pub keys: bool,
    #[doc(hidden)] pub release_keys: bool,
}

/// Live headless wrapper around [`OverlayHost`].
#[doc(hidden)] pub struct HeadlessOverlay {
    host: OverlayHost,
    presence: HeadlessOverlayPresence,
    virtual_t: f64,
    frame: [f32; 4],
    display_id: u32,
    created_notified: bool,
    placement_dirty: bool,
    retarget_display: bool,
    virtual_area: Option<(f32, f32)>,
    placed: Option<Value>,
}

impl HeadlessOverlay {
    /// Builds a ready-to-place headless overlay from an [`OverlayHost`], applying `args.scene`
    /// (when `apply_scene` is true) before `setup` and the first frame.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn prepare(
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
            rt.headless_chrome(Chrome { full_size_content: false, traffic_lights: None, drag_regions: false }, None, true);
            rt.set_window_key(Some(name));
            rt.set_system_dark(dark);
            rt.set_respect_user_font_smoothing(false);
            rt.set_host_trackpad_momentum(false);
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
            retarget_display: true,
            virtual_area,
            placed: None,
        };
        if initial_shown || out.host.core.options.prewarm {
            out.notify_created_once();
        }
        Ok(out)
    }

    /// The overlay's key (`OverlaySpec::name`).
    #[inline] #[doc(hidden)] pub fn key(&self) -> &'static str { self.host.core.name }
    #[inline] #[doc(hidden)] pub fn rt(&self) -> &RuntimeCore { self.host.app.rt() }
    #[inline] #[doc(hidden)] pub fn rt_mut(&mut self) -> &mut RuntimeCore { self.host.app.rt_mut() }
    #[inline] #[doc(hidden)] pub fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) { self.host.app.with_driver(f); }
    #[inline] #[doc(hidden)] pub fn frame(&self) -> [f32; 4] { self.frame }
    #[inline] #[doc(hidden)] pub fn size(&self) -> (f32, f32) { (self.frame[2], self.frame[3]) }
    #[inline] #[doc(hidden)] pub fn placed(&self) -> Option<Value> { self.placed.clone() }
    #[inline] #[doc(hidden)] pub fn drawing(&self) -> bool { !self.host.core.closed && self.presence.drawing() }
    #[inline] #[doc(hidden)] pub fn finished(&self) -> bool { self.host.core.closed }
    #[inline] #[doc(hidden)] pub fn fading(&self) -> bool { !self.host.core.closed && self.presence.fading() }
    #[inline] #[doc(hidden)] pub fn has_waiting_after_committed(&self) -> bool {
        self.host.core.after_committed.has_waiting_commit()
    }
    #[doc(hidden)] pub fn deliver_committed_headless(&mut self) {
        for id in self.host.core.after_committed.take_waiting_ids() {
            let _ = self.host.app.deliver_after_committed(id, super::CommittedOutcome::Committed);
        }
    }
    #[inline] #[doc(hidden)] pub fn opacity(&self) -> f32 { if self.host.core.closed { 0.0 } else { self.presence.alpha(self.virtual_t) } }

    /// Stacking level above all ordinary and `always_on_top` windows (`0` and `1`).
    #[inline]
    #[doc(hidden)] pub fn z_rank(&self) -> u8 {
        match self.host.core.options.level {
            OverlayLevel::Status => 2,
            OverlayLevel::AboveStatus => 3,
            OverlayLevel::AboveOverlays => 4,
        }
    }

    /// Effective click-through state for pointer routing and default `WindowPool` targeting.
    #[inline]
    #[doc(hidden)] pub fn click_through(&self) -> bool {
        if !self.presence.accepts_input() || self.host.core.closed {
            return true;
        }
        self.host.core.options.input.resolved(self.host.core.interactive) == OverlayInput::None
    }

    /// True when local logical window point `local` intercepts pointer input under `OverlayInput`.
    #[doc(hidden)] pub fn hit_local(&self, local: (f32, f32)) -> bool {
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
    #[doc(hidden)] pub fn can_key(&self) -> bool {
        !self.host.core.closed
            && self.presence.accepts_input()
            && self.host.core.options.keys.takes_keys()
    }

    #[inline] #[doc(hidden)] pub fn has_compositor(&self) -> bool { self.host.app.has_compositor() }
    #[inline] #[doc(hidden)] pub fn compositor_features(&self) -> rune_gpu::Features { self.host.app.compositor_features() }
    #[doc(hidden)] pub fn render_compositor(&mut self, args: crate::frame::compositor::CompositorArgs<'_>) -> bool { self.host.app.render_compositor(args) }
    #[doc(hidden)] pub fn compositor_summary(&mut self, device: &rune_gpu::Device) -> Option<String> { self.host.app.compositor_summary(device) }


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
    #[doc(hidden)] pub fn resolve_frame(&mut self, desktop: &dyn HeadlessDesktop, scale: f32) {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let pinned = (!self.retarget_display
            && self.placed.is_some()
            && !self.host.core.options.follow_pointer
            && self.host.core.options.display == DisplayTarget::UnderPointer)
            .then_some(self.display_id);
        let project_outside = self.host.core.options.placement.is_some_and(OverlayPlacement::is_follow_pointer);
        let (display_id, origin, area, local_pointer) =
            resolve_display(desktop, &self.host.core.options.display, self.virtual_area, pinned, project_outside);
        let core = &mut self.host.core;
        let mode = core.sizing.mode;
        let mut at = Placement { size: (sanitize_dim(core.canvas_size.0), sanitize_dim(core.canvas_size.1)), ..core.at };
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
        let local = local_rect_for_pointer_with_policy_and_insets(
            at, core.options.placement, area, mode, local_pointer, core.pointer_edge, core.options.pointer_insets,
        );
        let frame = [
            clamp_f32(f64::from(sanitize_coord(origin.0)) + f64::from(sanitize_coord(local[0]))),
            clamp_f32(f64::from(sanitize_coord(origin.1)) + f64::from(sanitize_coord(local[1]))),
            sanitize_dim(local[2]),
            sanitize_dim(local[3]),
        ];
        core.at.size = (frame[2], frame[3]);
        core.last_work_area = Some(area);
        self.display_id = display_id;
        self.frame = frame;
        self.placement_dirty = false;
        self.retarget_display = false;
        let phys_origin = ((f64::from(frame[0]) * f64::from(scale)).round() as i32, (f64::from(frame[1]) * f64::from(scale)).round() as i32);
        {
            let rt = self.host.app.rt_mut();
            rt.set_viewport((frame[2], frame[3]), scale);
            let _moved = rt.set_window_origin((frame[0], frame[1]));
            rt.set_window_pixels(Some(phys_origin));
        }
        *crate::sync::lock_unpoisoned(&core.shared.screen_transform) = Some((phys_origin, scale));
        core.report_placement(&mut *self.host.app, (local[0], local[1]), (frame[2], frame[3]), local_pointer);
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
                    self.retarget_display = true;
                }
                PresenceEffect::InputStopped => {
                    self.host.core.presence = Presence::Hidden { release_at: None };
                    app_ref.keys_lost();
                    app_ref.driver(|rt, app| {
                        rt.cancel_popups(app);
                        rt.cancel_file_dialogs(app);
                        rt.cancel_shares(app);
                        rt.cancel_auth_sessions(app);
                        rt.cancel_user_presence(app);
                        rt.cancel_payments(app);
                    });
                    app_ref.rt_mut().cancel_pointer();
                    self.host.core.drop_injected_pointers();
                }
                PresenceEffect::Hidden => {
                    self.host.core.presence = Presence::Hidden { release_at: None };
                    app_ref.driver(|rt, app| {
                        rt.set_live_visible(app, false);
                        for id in rt.take_after_presented() {
                            let _ = rt.deliver_after_presented(app, id, crate::PresentedOutcome::Discarded);
                        }
                    });
                    let _ran = app_ref.run_after_hidden();
                    for id in self.host.core.after_committed.take_waiting_ids() {
                        let _ = app_ref.deliver_after_committed(id, super::CommittedOutcome::NotCommitted);
                    }
                }
            }
        }
        if self.presence.accepts_input() {
            self.notify_created_once();
        }
    }

    /// Closes this overlay permanently (matching `OverlayHandle::close`).
    #[doc(hidden)] pub fn close_now(&mut self) {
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
        self.host.core.close_after_committed(&mut *self.host.app);
        let app_ref: &mut dyn OverlayApp = &mut *self.host.app;
        app_ref.driver(|rt, app| {
            rt.cancel_after_presented(app);
            rt.cancel_frame_captures(app, crate::CaptureError::WindowClosed);
            rt.cancel_file_dialogs(app);
        });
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
    #[doc(hidden)] pub fn tick_presence(&mut self, t: f64) {
        self.virtual_t = t;
        if self.host.core.closed { return; }
        let effects = self.presence.step(PresenceEvent::Tick { t });
        self.apply_presence_effects(effects);
    }

    /// True if any handle update, callback, request, or shell request is waiting to drain.
    #[doc(hidden)] pub fn pending(&self) -> bool {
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
    #[doc(hidden)] pub fn drain(&mut self, desktop: &dyn HeadlessDesktop, t: f64) -> HeadlessOverlayChanges {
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
        if let Some(follow) = req.follow_pointer {
            self.host.core.options.follow_pointer = follow;
            if follow { self.retarget_display = true; }
        }
        if let Some(placement) = req.placement {
            self.host.core.options.placement = placement;
            self.placement_dirty = true;
            self.retarget_display = true;
        }
        if let Some(policy) = req.pointer_edge {
            self.host.core.pointer_edge = policy;
            self.placement_dirty = true;
        }
        if let Some(insets) = req.pointer_insets {
            self.host.core.options.pointer_insets = insets;
            self.placement_dirty = true;
        }
        if let Some(display) = req.display {
            self.host.core.options.display = display;
            self.placement_dirty = true;
            self.retarget_display = true;
        }
        if req.refollow {
            self.placement_dirty = true;
            self.retarget_display = true;
        }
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
        if req.poll { self.host.core.apply_poll_wake(&mut *self.host.app); }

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
        if !self.presence.drawing() {
            let _ran = self.host.app.run_after_hidden();
        }
        let new_committed = self.host.app.take_after_committed();
        if !new_committed.is_empty() {
            if self.presence.drawing() {
                let evicted = self.host.core.after_committed.push(
                    super::committed::Batch::WaitingCommit { ids: new_committed.into() },
                );
                for id in evicted {
                    let _ = self.host.app.deliver_after_committed(id, super::CommittedOutcome::NotCommitted);
                }
            } else {
                for id in new_committed {
                    let _ = self.host.app.deliver_after_committed(id, super::CommittedOutcome::NotCommitted);
                }
            }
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
    #[doc(hidden)] pub fn print_scenes(host: &OverlayHost, as_json: bool) {
        let names = host.app.scene_names();
        if as_json {
            println!("{}", json!(names));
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
    desktop: &dyn HeadlessDesktop,
    target: &DisplayTarget,
    virtual_area: Option<(f32, f32)>,
    pinned: Option<u32>,
    project_outside: bool,
) -> (u32, (f32, f32), (f32, f32), Option<(f32, f32)>) {
    let desktop_pointer = desktop.pointer();
    if let Some((w, h)) = virtual_area {
        let local_ptr = desktop_pointer.and_then(|(px, py)| {
            let (px, py) = (px as f32, py as f32);
            (project_outside || (px >= 0.0 && py >= 0.0 && px < w && py < h)).then_some((px, py))
        });
        return (desktop.primary_display_id(), (0.0, 0.0), (w.max(1.0), h.max(1.0)), local_ptr);
    }
    let id = match target {
        DisplayTarget::Id(id) => id.virtual_id(),
        DisplayTarget::Native(id) => Some(id.virtual_id()),
        DisplayTarget::Primary | DisplayTarget::UnderPointer => None,
    };
    let count = desktop.display_count();
    let mut bounds = Vec::with_capacity(count);
    let mut primary = None;
    let mut pinned_idx = None;
    let mut id_idx = None;
    for i in 0..count {
        let d = desktop.display_at(i);
        bounds.push([d.frame[0], d.frame[1], d.frame[0] + d.frame[2], d.frame[1] + d.frame[3]]);
        if primary.is_none() && d.primary {
            primary = Some(i);
        }
        if pinned_idx.is_none() && pinned == Some(d.id) {
            pinned_idx = Some(i);
        }
        if id_idx.is_none() && id == Some(i64::from(d.id)) {
            id_idx = Some(i);
        }
    }
    let requested = pinned_idx.or(id_idx);
    let pointer = desktop_pointer.filter(|_| pinned_idx.is_none() && *target == DisplayTarget::UnderPointer);
    let idx = super::options::choose_display(&bounds, primary, requested, pointer).unwrap_or(0);
    let d = desktop.display_at(idx);
    let local_ptr = desktop_pointer.and_then(|(px, py)| {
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
#[doc(hidden)] pub fn overlay_defaults_from_app<S: 'static>(app: &crate::app::App<S>) -> OverlayDefaults {
    OverlayDefaults::from_spec(
        &app.spec,
        AppOverlayDefaults {
            font_smoothing: app.runtime.font_smoothing,
            wheel_glide: app.runtime.wheel_glide,
            wheel_curve: app.runtime.wheel_curve,
            wheel_line: app.runtime.wheel_line,
            trackpad_scroll_multiplier: app.runtime.trackpad_scroll_multiplier,
            trackpad_momentum: app.runtime.trackpad_momentum,
            in_window_popup_menus: app.runtime.in_window_popup_menus,
        },
        app.runtime.emoji_family.clone(),
        app.prewarm_effects,
        app.gpu_loss_latch.clone(),
    )
    .with_prewarm_shaders(app.prewarm_shaders.clone())
}
