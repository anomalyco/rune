//! Type-erased in-canvas `OverlaySpec<T>` runtime entry for single-canvas web hosts.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::el::Tx;
use crate::overlay::{
    Availability, KeyRequest, OverlayHandle, OverlaySpec, Placement, Shared, Visibility,
    options::{OverlayCapabilities, OverlayCreated, local_rect_with_pointer_policy},
};
use crate::runtime::shared_state::SplitRuntime;
use crate::runtime::{AppDriver, RuntimeCore};
use crate::text::TextSystem;
use crate::{Env, KeyPolicy, OverlayInput, OverlayLevel, OverlayOptions, OverlaySupport, PointerButton, Waker};

use super::geom::{ZBand, point_in_rect, sanitize_coord, sanitize_dim, sanitize_scale};

/// Defaults inherited from the owning `App<S>` when creating a web overlay.
#[derive(Clone)]
#[doc(hidden)] pub struct WebOverlayDefaults {
    #[doc(hidden)] pub fonts: &'static [&'static [u8]],
    #[doc(hidden)] pub families: (&'static str, &'static str),
    #[doc(hidden)] pub emoji_family: Option<String>,
    #[doc(hidden)] pub script_fallbacks: crate::text::ScriptFallbackMap,
    #[doc(hidden)] pub family_features: crate::text::FamilyFeatureMap,
    #[doc(hidden)] pub font_smoothing: crate::FontSmoothing,
    #[doc(hidden)] pub wheel_glide: bool,
    #[doc(hidden)] pub wheel_curve: crate::WheelCurve,
    #[doc(hidden)] pub wheel_line: Option<f32>,
    #[doc(hidden)] pub trackpad_momentum: Option<bool>,
    #[doc(hidden)] pub in_window_popup_menus: bool,
}

impl Default for WebOverlayDefaults {
    fn default() -> Self {
        Self {
            fonts: &[],
            families: ("Inter", "IBM Plex Mono"),
            emoji_family: None,
            script_fallbacks: Default::default(),
            family_features: Default::default(),
            font_smoothing: crate::FontSmoothing::default(),
            wheel_glide: true,
            wheel_curve: crate::WheelCurve::default(),
            wheel_line: None,
            trackpad_momentum: None,
            in_window_popup_menus: false,
        }
    }
}

/// Deferred overlay builder queued via `AppHandle::overlay` on `wasm32`.
#[doc(hidden)] pub type WebOverlayBuilder = Box<dyn FnOnce(&WebOverlayDefaults) -> PendingWebOverlay + Send>;

/// Builds a deferred [`WebOverlayBuilder`] paired with its connected [`OverlayHandle<T>`].
#[doc(hidden)] pub fn make_pending_web_overlay<T: 'static>(
    build: impl FnOnce() -> (OverlaySpec<T>, T) + Send + 'static,
) -> (WebOverlayBuilder, OverlayHandle<T>) {
    let (shared, handle) = OverlayHandle::<T>::pending();
    let builder: WebOverlayBuilder = Box::new(move |defaults| {
        let (spec, state) = build();
        PendingWebOverlay::from_parts(spec, state, defaults, shared)
    });
    (builder, handle)
}

/// Unstarted type-erased overlay destined for the web in-canvas manager.
#[doc(hidden)] pub struct PendingWebOverlay(#[doc(hidden)] pub Box<dyn InCanvasOverlay>);

impl PendingWebOverlay {
    #[doc(hidden)] pub fn new<T: 'static>(
        spec: OverlaySpec<T>,
        state: T,
        defaults: &WebOverlayDefaults,
    ) -> (Self, OverlayHandle<T>) {
        let (shared, handle) = OverlayHandle::<T>::pending();
        (Self::from_parts(spec, state, defaults, shared), handle)
    }

    fn from_parts<T: 'static>(
        mut spec: OverlaySpec<T>,
        state: T,
        defaults: &WebOverlayDefaults,
        shared: Arc<Shared<T>>,
    ) -> Self {
        if spec.runtime.emoji_family.is_none() {
            spec.runtime.emoji_family = defaults.emoji_family.clone();
        }
        if spec.runtime.script_fallbacks.is_empty() {
            spec.runtime.script_fallbacks = defaults.script_fallbacks.clone();
        }
        if spec.runtime.family_features.is_empty() {
            spec.runtime.family_features = defaults.family_features.clone();
        }
        spec.runtime.font_smoothing = spec.font_smoothing.unwrap_or(defaults.font_smoothing);
        spec.runtime.wheel_glide = spec.wheel_glide.unwrap_or(defaults.wheel_glide);
        spec.runtime.wheel_curve = spec.wheel_curve.unwrap_or(defaults.wheel_curve);
        spec.runtime.wheel_line = spec.wheel_line.unwrap_or(defaults.wheel_line);
        spec.runtime.trackpad_momentum = spec.trackpad_momentum.or(defaults.trackpad_momentum);
        spec.runtime.in_window_popup_menus =
            spec.in_window_popup_menus.unwrap_or(defaults.in_window_popup_menus);
        let at = Placement {
            size: (sanitize_dim(spec.size.0), sanitize_dim(spec.size.1)),
            edge: spec.edge,
            margin: sanitize_coord(spec.margin),
            align: spec.align,
            inset: sanitize_coord(spec.inset),
        };
        let input = spec.options.input.resolved(spec.interactive);
        let level = spec.options.level;
        let keys = spec.options.keys;
        let text = TextSystem::for_window(defaults.fonts, defaults.families);
        crate::app::runtime_init::seed_default_svg_fonts(defaults.fonts, defaults.families);
        let mut rt = SplitRuntime::new(
            RuntimeCore::new(at.size, Env::default(), text),
            state,
            spec.view,
        );
        rt.configure(spec.runtime);
        rt.on_key = spec.on_key;
        rt.poll = spec.poll;
        {
            let core = rt.core_mut();
            core.transparent = true;
            core.set_window_key(Some(spec.name));
            core.set_os_drag(false);
            core.host.open_urls_natively = true;
            core.enable_live_page_url();
            core.frame.set_record_events(false);
            crate::render::cpu_boot::attach_text(&mut core.text.atlas);
            core.set_renderer_kind(crate::RendererKind::Cpu);
        }
        shared.core.init_pointer_edge(spec.pointer_edge);
        Self(Box::new(TypedInCanvasOverlay {
            name: spec.name,
            shared,
            at,
            options: spec.options,
            pointer_edge: spec.pointer_edge,
            interactive: spec.interactive,
            level,
            keys,
            input,
            on_created: spec.on_created,
            on_availability: spec.on_availability,
            on_outside_press: spec.on_outside_press,
            setup: spec.setup,
            rt,
            rect: [0.0, 0.0, at.size.0, at.size.1],
            visible: false,
            available_notified: false,
            wake: None,
            pending_presented: Vec::new(),
            pending_committed: Vec::new(),
        }))
    }
}

/// Capabilities advertised to web in-canvas overlays via `OverlayCreated` / `OverlayHandle`.
#[doc(hidden)] pub const fn web_overlay_capabilities(keys: KeyPolicy) -> OverlayCapabilities {
    OverlayCapabilities {
        capture_exclusion: OverlaySupport::Unsupported,
        nonactivating_keys: match keys {
            KeyPolicy::None => OverlaySupport::Unsupported,
            KeyPolicy::OnDemand | KeyPolicy::Exclusive => OverlaySupport::Supported,
        },
        global_pointer: OverlaySupport::Unsupported,
        placement: OverlaySupport::Supported,
        always_on_top: OverlaySupport::Supported,
        click_through: OverlaySupport::Supported,
        idle_inhibit: OverlaySupport::Unsupported,
        shortcuts_inhibit: OverlaySupport::Unsupported,
        outside: OverlaySupport::Unsupported,
    }
}

/// Changes produced by draining an overlay's handle requests in one turn.
#[derive(Default)]
#[doc(hidden)] pub struct OverlayDrain {
    #[doc(hidden)] pub changed: bool,
    #[doc(hidden)] pub closed: bool,
    #[doc(hidden)] pub request_keys: bool,
    #[doc(hidden)] pub release_keys: bool,
    #[doc(hidden)] pub became_hidden: bool,
    #[doc(hidden)] pub became_visible: bool,
}

/// Non-generic runtime interface for one in-canvas overlay.
#[doc(hidden)] pub trait InCanvasOverlay {
    fn z_band(&self) -> ZBand;
    fn visible(&self) -> bool;
    fn rect(&self) -> [f32; 4];
    fn keys(&self) -> KeyPolicy;
    fn accepts_pointer(&self, canvas_pos: (f32, f32)) -> bool;
    fn collect_click_through(&self, out: &mut Vec<f32>) -> bool;
    fn connect(
        &mut self,
        canvas: (f32, f32),
        pointer: Option<(f32, f32)>,
        env: Env,
        wake: Waker,
        live_wake: Waker,
        wall_start: crate::time::Instant,
    );
    fn reposition(&mut self, canvas: (f32, f32), pointer: Option<(f32, f32)>, scale: f32) -> bool;
    fn drain(&mut self, canvas: (f32, f32), pointer: Option<(f32, f32)>, scale: f32) -> OverlayDrain;
    fn fire_outside_press(&mut self, button: PointerButton) -> bool;
    fn mark_presented(&mut self);
    fn rt(&self) -> &RuntimeCore;
    fn rt_mut(&mut self) -> &mut RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn close_now(&mut self);
}

type AfterCommitted<T> = Box<dyn FnOnce(&mut T, crate::CommittedOutcome, &mut Tx) + Send>;

struct TypedInCanvasOverlay<T: 'static> {
    name: &'static str,
    shared: Arc<Shared<T>>,
    at: Placement,
    options: OverlayOptions,
    pointer_edge: crate::PointerEdgePolicy,
    interactive: bool,
    level: OverlayLevel,
    keys: KeyPolicy,
    input: OverlayInput,
    on_created: Option<Box<dyn FnMut(OverlayCreated)>>,
    on_availability: Option<fn(&mut T, Availability, &mut Tx)>,
    on_outside_press: Option<fn(&mut T, PointerButton, &mut Tx)>,
    setup: Option<fn(&mut T, Waker)>,
    rt: SplitRuntime<T>,
    rect: [f32; 4],
    visible: bool,
    available_notified: bool,
    wake: Option<Waker>,
    pending_presented: Vec<crate::overlay::AfterPresented<T>>,
    pending_committed: Vec<AfterCommitted<T>>,
}

impl<T: 'static> TypedInCanvasOverlay<T> {
    fn sync_rect(&mut self, canvas: (f32, f32), pointer: Option<(f32, f32)>, scale: f32) -> bool {
        let next = local_rect_with_pointer_policy(
            self.at,
            self.options.placement,
            canvas,
            pointer,
            self.pointer_edge,
        );
        let next = [
            sanitize_coord(next[0]),
            sanitize_coord(next[1]),
            sanitize_dim(next[2]),
            sanitize_dim(next[3]),
        ];
        let moved = self.rect != next;
        self.rect = next;
        let core = self.rt.core_mut();
        let _ = core.set_window_origin((next[0], next[1]));
        core.set_viewport((next[2], next[3]), sanitize_scale(scale));
        moved
    }

    fn flush_after_hidden(&mut self) {
        let callbacks = crate::sync::lock_unpoisoned(&self.shared.after_hidden).take();
        for f in callbacks {
            self.rt.update(f);
        }
    }

    fn fail_pending_committed(&mut self) {
        for f in std::mem::take(&mut self.pending_committed) {
            self.rt.update(|s, tx| f(s, crate::CommittedOutcome::NotCommitted, tx));
        }
    }

    fn close_queues(&mut self) {
        let u = crate::sync::lock_unpoisoned(&self.shared.updates).close();
        let h = crate::sync::lock_unpoisoned(&self.shared.after_hidden).close();
        let p = crate::sync::lock_unpoisoned(&self.shared.after_presented).close();
        let c = crate::sync::lock_unpoisoned(&self.shared.after_committed).close();
        drop((u, h));
        self.shared.core.closed.store(true, Ordering::Release);
        for f in std::mem::take(&mut self.pending_presented).into_iter().chain(p) {
            self.rt.update(|s, tx| f(s, crate::PresentedOutcome::Discarded, tx));
        }
        for f in std::mem::take(&mut self.pending_committed).into_iter().chain(c) {
            self.rt.update(|s, tx| f(s, crate::CommittedOutcome::NotCommitted, tx));
        }
        self.rt.with_scoped_driver(|core, app| {
            for _ in 0..16 {
                core.cancel_after_presented(app);
                core.cancel_frame_captures(app, crate::CaptureError::WindowClosed);
                if !core.has_pending_after_presented() && !core.has_pending_frame_captures() {
                    break;
                }
            }
        });
        self.wake = None;
        self.shared.core.finish_close();
    }
}

impl<T: 'static> Drop for TypedInCanvasOverlay<T> {
    fn drop(&mut self) {
        self.close_queues();
    }
}

impl<T: 'static> InCanvasOverlay for TypedInCanvasOverlay<T> {
    fn z_band(&self) -> ZBand { ZBand::for_overlay(self.level) }
    fn visible(&self) -> bool { self.visible }
    fn rect(&self) -> [f32; 4] { self.rect }
    fn keys(&self) -> KeyPolicy { self.keys }

    fn accepts_pointer(&self, canvas_pos: (f32, f32)) -> bool {
        if !self.visible || !point_in_rect(self.rect, canvas_pos) {
            return false;
        }
        match self.input {
            OverlayInput::None => false,
            OverlayInput::All | OverlayInput::Legacy => true,
            OverlayInput::Regions => {
                let zoom = self.rt.core().zoom().max(1e-3);
                let local = (
                    (canvas_pos.0 - self.rect[0]) / zoom,
                    (canvas_pos.1 - self.rect[1]) / zoom,
                );
                self.rt.core().hit_regions().iter().any(|&r| point_in_rect(r, local))
            }
        }
    }

    fn collect_click_through(&self, out: &mut Vec<f32>) -> bool {
        if !self.visible {
            return false;
        }
        let [ox, oy, ow, oh] = self.rect;
        if !(ow > 0.0 && oh > 0.0) {
            return false;
        }
        let core = self.rt.core();
        let active = core.pressing() || core.pointer_captured() || core.touching() || core.popup_menu().is_some();
        match self.input {
            OverlayInput::None => false,
            OverlayInput::All | OverlayInput::Legacy => {
                out.extend_from_slice(&[ox, oy, ox + ow, oy + oh]);
                active
            }
            OverlayInput::Regions => {
                let zoom = core.zoom().max(1e-3);
                let (x1, y1) = (ox + ow, oy + oh);
                for &r in core.hit_regions() {
                    let rx0 = (ox + r[0] * zoom).max(ox);
                    let ry0 = (oy + r[1] * zoom).max(oy);
                    let rx1 = (ox + r[2] * zoom).min(x1);
                    let ry1 = (oy + r[3] * zoom).min(y1);
                    if rx0 < rx1 && ry0 < ry1 {
                        out.extend_from_slice(&[rx0, ry0, rx1, ry1]);
                    }
                }
                active
            }
        }
    }

    fn connect(
        &mut self,
        canvas: (f32, f32),
        pointer: Option<(f32, f32)>,
        env: Env,
        wake: Waker,
        live_wake: Waker,
        wall_start: crate::time::Instant,
    ) {
        let _ = self.name;
        let caps = web_overlay_capabilities(self.keys);
        *crate::sync::lock_unpoisoned(&self.shared.core.native) = (None, caps);
        self.shared.core.availability.store(1, Ordering::Release);
        *crate::sync::lock_unpoisoned(&self.shared.core.wake) = Some(wake.clone());
        self.wake = Some(wake.clone());
        self.rt.set_live_waker(live_wake);
        self.rt.core_mut().wall_start = Some(wall_start);
        self.rt.core_mut().set_system_dark(env.system_dark);
        self.rt.set_live_visible(false);
        let _ = self.sync_rect(canvas, pointer, env.scale);
        if let Some(setup) = self.setup.take() {
            self.rt.in_turn_scope_state(|state| setup(state, wake));
        }
        if let Some(mut on_created) = self.on_created.take() {
            on_created(OverlayCreated { window_number: None, capabilities: caps });
        }
    }

    fn reposition(&mut self, canvas: (f32, f32), pointer: Option<(f32, f32)>, scale: f32) -> bool {
        self.sync_rect(canvas, pointer, scale)
    }

    fn drain(&mut self, canvas: (f32, f32), pointer: Option<(f32, f32)>, scale: f32) -> OverlayDrain {
        let mut out = OverlayDrain::default();
        if self.shared.core.is_closed() {
            out.closed = true;
            if self.visible {
                self.visible = false;
                out.became_hidden = true;
                out.changed = true;
            }
            self.close_queues();
            return out;
        }
        let req = std::mem::take(&mut *crate::sync::lock_unpoisoned(&self.shared.core.requests));
        let mut geometry_dirty = false;
        if let Some(input) = req.input {
            self.input = input.resolved(self.interactive);
            out.changed = true;
        }
        if let Some(placement) = req.placement {
            self.options.placement = placement;
            geometry_dirty = true;
        }
        if let Some(policy) = req.pointer_edge {
            self.pointer_edge = policy;
            geometry_dirty = true;
        }
        if let Some(edge) = req.edge {
            self.at.edge = edge;
            geometry_dirty = true;
        }
        if let Some(margin) = req.margin {
            self.at.margin = sanitize_coord(margin);
            geometry_dirty = true;
        }
        if let Some((align, inset)) = req.align {
            self.at.align = align;
            self.at.inset = sanitize_coord(inset);
            geometry_dirty = true;
        }
        if let Some((w, h)) = req.size {
            self.at.size = (sanitize_dim(w), sanitize_dim(h));
            geometry_dirty = true;
        }
        let updates = crate::sync::lock_unpoisoned(&self.shared.updates).take();
        for f in updates {
            if self.rt.update_if(f) {
                out.changed = true;
            }
        }
        let presented = crate::sync::lock_unpoisoned(&self.shared.after_presented).take();
        let committed = crate::sync::lock_unpoisoned(&self.shared.after_committed).take();
        let had_waiters = !presented.is_empty() || !committed.is_empty();
        self.pending_presented.extend(presented);
        self.pending_committed.extend(committed);
        if let Some(vis) = req.visibility {
            match vis {
                Visibility::Show(_) => {
                    if !self.visible {
                        self.visible = true;
                        self.rt.set_live_visible(true);
                        out.became_visible = true;
                        out.changed = true;
                        geometry_dirty = true;
                    }
                    if !self.available_notified {
                        self.available_notified = true;
                        if let Some(hook) = self.on_availability {
                            self.rt.update(|s, tx| hook(s, Availability::Available, tx));
                            out.changed = true;
                        }
                    }
                }
                Visibility::Hide(_) => {
                    if self.visible {
                        self.visible = false;
                        self.rt.set_live_visible(false);
                        out.became_hidden = true;
                        out.changed = true;
                    }
                    let cancelled = std::mem::take(&mut self.pending_presented);
                    for f in cancelled {
                        self.rt.update(|s, tx| f(s, crate::PresentedOutcome::Discarded, tx));
                    }
                    self.rt.with_scoped_driver(|core, app| core.cancel_after_presented(app));
                    self.fail_pending_committed();
                    self.flush_after_hidden();
                }
            }
        } else if !self.visible {
            self.fail_pending_committed();
            self.flush_after_hidden();
        }
        if self.visible && had_waiters {
            out.changed = true;
        }
        if let Some(key_req) = req.keys {
            match key_req {
                KeyRequest::Take if self.visible && self.keys != KeyPolicy::None => {
                    out.request_keys = true;
                }
                KeyRequest::Release => {
                    out.release_keys = true;
                }
                _ => {}
            }
        }
        if geometry_dirty && self.sync_rect(canvas, pointer, scale) {
            out.changed = true;
        }
        out
    }

    fn fire_outside_press(&mut self, button: PointerButton) -> bool {
        let Some(hook) = self.on_outside_press else { return false };
        if !self.visible {
            return false;
        }
        self.rt.update(|s, tx| hook(s, button, tx));
        true
    }

    fn mark_presented(&mut self) {
        if !self.visible {
            return;
        }
        let ids = self.rt.core_mut().take_after_presented();
        let presented = std::mem::take(&mut self.pending_presented);
        let committed = std::mem::take(&mut self.pending_committed);
        let any = !ids.is_empty() || !presented.is_empty() || !committed.is_empty();
        for f in presented {
            self.rt.update(|s, tx| f(s, crate::PresentedOutcome::Presented(None), tx));
        }
        for f in committed {
            self.rt.update(|s, tx| f(s, crate::CommittedOutcome::Committed, tx));
        }
        let core = self.rt.core_mut();
        for id in ids {
            core.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
        }
        if any && let Some(wake) = &self.wake {
            wake();
        }
    }

    fn rt(&self) -> &RuntimeCore { self.rt.core() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }

    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_scoped_driver(|core, driver| f(core, driver));
    }

    fn close_now(&mut self) {
        self.visible = false;
        self.close_queues();
    }
}