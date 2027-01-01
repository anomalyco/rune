//! Type-erased in-canvas `OverlaySpec<T>` runtime entry for single-canvas web hosts.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::app::config::CoreConfig;
use crate::el::Tx;
use crate::overlay::{
    Availability, KeyRequest, OverlayHandle, OverlaySpec, Placement, Shared, SharedCore, Visibility,
    options::{OverlayCapabilities, OverlayCreated, local_rect_with_pointer_policy_and_insets},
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
    #[doc(hidden)] pub family_size_adjust: crate::text::FamilySizeAdjustMap,
    #[doc(hidden)] pub font_smoothing: crate::FontSmoothing,
    #[doc(hidden)] pub wheel_glide: bool,
    #[doc(hidden)] pub wheel_curve: crate::WheelCurve,
    #[doc(hidden)] pub wheel_line: Option<f32>,
    #[doc(hidden)] pub trackpad_scroll_multiplier: f32,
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
            family_size_adjust: Default::default(),
            font_smoothing: crate::FontSmoothing::default(),
            wheel_glide: true,
            wheel_curve: crate::WheelCurve::default(),
            wheel_line: None,
            trackpad_scroll_multiplier: 1.0,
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
        let overrides = OverlayRuntimeOverrides {
            font_smoothing: spec.font_smoothing,
            wheel_glide: spec.wheel_glide,
            wheel_curve: spec.wheel_curve,
            wheel_line: spec.wheel_line,
            trackpad_scroll_multiplier: spec.trackpad_scroll_multiplier,
            trackpad_momentum: spec.trackpad_momentum,
            in_window_popup_menus: spec.in_window_popup_menus,
        };
        let raw_at = Placement {
            size: spec.size,
            edge: spec.edge,
            margin: spec.margin,
            align: spec.align,
            inset: spec.inset,
        };
        let (at, core) = prepare_overlay_core(&mut spec.runtime.core, overrides, raw_at, defaults);
        let mut rt = SplitRuntime::new(core, state, spec.view);
        rt.configure(spec.runtime);
        rt.on_key = spec.on_key;
        rt.poll = spec.poll;
        let mut options = spec.options;
        options.pointer_insets = spec.pointer_insets;
        init_overlay_core(rt.core_mut(), &shared.core, spec.name, spec.pointer_edge);
        shared.core.init_pointer_insets(options.pointer_insets);
        Self(Box::new(TypedInCanvasOverlay {
            state: OverlayState::new(
                spec.name,
                options,
                spec.pointer_edge,
                spec.interactive,
                at,
                spec.on_created,
            ),
            shared,
            on_availability: spec.on_availability,
            on_outside_press: spec.on_outside_press,
            on_outside_press_detail: spec.on_outside_press_detail,
            on_placement: spec.on_placement,
            last_reported_placement: None,
            setup: spec.setup,
            rt,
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

struct OverlayRuntimeOverrides {
    font_smoothing: Option<crate::FontSmoothing>,
    wheel_glide: Option<bool>,
    wheel_curve: Option<crate::WheelCurve>,
    wheel_line: Option<Option<f32>>,
    trackpad_scroll_multiplier: Option<f32>,
    trackpad_momentum: Option<bool>,
    in_window_popup_menus: Option<bool>,
}

#[inline(never)]
fn prepare_overlay_core(
    core_cfg: &mut CoreConfig,
    overrides: OverlayRuntimeOverrides,
    raw_at: Placement,
    defaults: &WebOverlayDefaults,
) -> (Placement, RuntimeCore) {
    if core_cfg.emoji_family.is_none() {
        core_cfg.emoji_family = defaults.emoji_family.clone();
    }
    if core_cfg.script_fallbacks.is_empty() {
        core_cfg.script_fallbacks = defaults.script_fallbacks.clone();
    }
    if core_cfg.family_features.is_empty() {
        core_cfg.family_features = defaults.family_features.clone();
    }
    if core_cfg.family_size_adjust.is_empty() {
        core_cfg.family_size_adjust = defaults.family_size_adjust.clone();
    }
    core_cfg.font_smoothing = overrides.font_smoothing.unwrap_or(defaults.font_smoothing);
    core_cfg.wheel_glide = overrides.wheel_glide.unwrap_or(defaults.wheel_glide);
    core_cfg.wheel_curve = overrides.wheel_curve.unwrap_or(defaults.wheel_curve);
    core_cfg.wheel_line = overrides.wheel_line.unwrap_or(defaults.wheel_line);
    core_cfg.trackpad_scroll_multiplier = overrides
        .trackpad_scroll_multiplier
        .unwrap_or(defaults.trackpad_scroll_multiplier);
    core_cfg.trackpad_momentum = overrides.trackpad_momentum.or(defaults.trackpad_momentum);
    core_cfg.in_window_popup_menus =
        overrides.in_window_popup_menus.unwrap_or(defaults.in_window_popup_menus);
    let at = Placement {
        size: (sanitize_dim(raw_at.size.0), sanitize_dim(raw_at.size.1)),
        edge: raw_at.edge,
        margin: sanitize_coord(raw_at.margin),
        align: raw_at.align,
        inset: sanitize_coord(raw_at.inset),
    };
    let text = TextSystem::for_window(defaults.fonts, defaults.families);
    crate::app::runtime_init::seed_default_svg_fonts(defaults.fonts, defaults.families);
    (at, RuntimeCore::new(at.size, Env::default(), text))
}

#[inline(never)]
fn init_overlay_core(
    core: &mut RuntimeCore,
    shared_core: &SharedCore,
    name: &'static str,
    pointer_edge: crate::PointerEdgePolicy,
) {
    core.transparent = true;
    core.set_window_key(Some(name));
    core.set_os_drag(false);
    core.host.open_urls_natively = true;
    core.enable_live_page_url();
    core.frame.set_record_events(false);
    crate::render::cpu_boot::attach_text(&mut core.text.atlas);
    core.set_renderer_kind(crate::RendererKind::Cpu);
    shared_core.init_pointer_edge(pointer_edge);
}

#[inline(never)]
fn cancel_pending_close_callbacks(core: &mut RuntimeCore, app: &mut dyn AppDriver) {
    for _ in 0..16 {
        core.cancel_after_presented(app);
        core.cancel_frame_captures(app, crate::CaptureError::WindowClosed);
        if !core.has_pending_after_presented() && !core.has_pending_frame_captures() {
            break;
        }
    }
}

struct DrainPlan {
    visibility: Option<Visibility>,
    keys: Option<KeyRequest>,
    geometry_dirty: bool,
}

enum DrainOp {
    SetLiveVisible(bool),
    NotifyAvailable,
    CancelPresented,
    FlushHidden,
}

/// Non-generic geometry, visibility, and callback metadata shared across all `T` overlays.
struct OverlayState {
    name: &'static str,
    at: Placement,
    options: OverlayOptions,
    pointer_edge: crate::PointerEdgePolicy,
    interactive: bool,
    level: OverlayLevel,
    keys: KeyPolicy,
    input: OverlayInput,
    on_created: Option<Box<dyn FnMut(OverlayCreated)>>,
    rect: [f32; 4],
    visible: bool,
    available_notified: bool,
    wake: Option<Waker>,
}

impl OverlayState {
    #[inline(never)]
    fn new(
        name: &'static str,
        options: OverlayOptions,
        pointer_edge: crate::PointerEdgePolicy,
        interactive: bool,
        at: Placement,
        on_created: Option<Box<dyn FnMut(OverlayCreated)>>,
    ) -> Self {
        let input = options.input.resolved(interactive);
        let level = options.level;
        let keys = options.keys;
        Self {
            name,
            at,
            options,
            pointer_edge,
            interactive,
            level,
            keys,
            input,
            on_created,
            rect: [0.0, 0.0, at.size.0, at.size.1],
            visible: false,
            available_notified: false,
            wake: None,
        }
    }

    #[inline(never)]
    fn sync_rect(
        &mut self,
        core: &mut RuntimeCore,
        canvas: (f32, f32),
        pointer: Option<(f32, f32)>,
        scale: f32,
    ) -> bool {
        let next = local_rect_with_pointer_policy_and_insets(
            self.at,
            self.options.placement,
            canvas,
            pointer,
            self.pointer_edge,
            self.options.pointer_insets,
        );
        let next = [
            sanitize_coord(next[0]),
            sanitize_coord(next[1]),
            sanitize_dim(next[2]),
            sanitize_dim(next[3]),
        ];
        let moved = self.rect != next;
        self.rect = next;
        let _ = core.set_window_origin((next[0], next[1]));
        core.set_viewport((next[2], next[3]), sanitize_scale(scale));
        moved
    }

    #[inline(never)]
    fn accepts_pointer(&self, core: &RuntimeCore, canvas_pos: (f32, f32)) -> bool {
        if !self.visible || !point_in_rect(self.rect, canvas_pos) {
            return false;
        }
        match self.input {
            OverlayInput::None => false,
            OverlayInput::All | OverlayInput::Legacy => true,
            OverlayInput::Regions => {
                let zoom = core.zoom().max(1e-3);
                let local = (
                    (canvas_pos.0 - self.rect[0]) / zoom,
                    (canvas_pos.1 - self.rect[1]) / zoom,
                );
                core.hit_regions().iter().any(|&r| point_in_rect(r, local))
            }
        }
    }

    #[inline(never)]
    fn collect_click_through(&self, core: &RuntimeCore, out: &mut Vec<f32>) -> bool {
        if !self.visible {
            return false;
        }
        let [ox, oy, ow, oh] = self.rect;
        if !(ow > 0.0 && oh > 0.0) {
            return false;
        }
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

    #[inline(never)]
    fn begin_connect(
        &mut self,
        shared: &SharedCore,
        core: &mut RuntimeCore,
        env: Env,
        wake: Waker,
        live_wake: Waker,
        wall_start: crate::time::Instant,
    ) -> OverlayCapabilities {
        let _ = self.name;
        let caps = web_overlay_capabilities(self.keys);
        *crate::sync::lock_unpoisoned(&shared.native) = (None, caps);
        shared.availability.store(1, Ordering::Release);
        *crate::sync::lock_unpoisoned(&shared.wake) = Some(wake.clone());
        self.wake = Some(wake);
        core.set_live_waker(live_wake);
        core.wall_start = Some(wall_start);
        core.set_system_dark(env.system_dark);
        caps
    }

    #[inline(never)]
    fn finish_connect(&mut self, capabilities: OverlayCapabilities) {
        if let Some(mut on_created) = self.on_created.take() {
            on_created(OverlayCreated { window_number: None, capabilities });
        }
    }

    #[inline(never)]
    fn begin_drain(&mut self, shared: &SharedCore, out: &mut OverlayDrain) -> Option<DrainPlan> {
        if shared.is_closed() {
            out.closed = true;
            if self.visible {
                self.visible = false;
                out.became_hidden = true;
                out.changed = true;
            }
            return None;
        }
        let req = std::mem::take(&mut *crate::sync::lock_unpoisoned(&shared.requests));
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
        if let Some(insets) = req.pointer_insets {
            self.options.pointer_insets = insets;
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
        Some(DrainPlan { visibility: req.visibility, keys: req.keys, geometry_dirty })
    }

    #[inline(never)]
    fn finish_drain(
        &mut self,
        plan: DrainPlan,
        had_waiters: bool,
        out: &mut OverlayDrain,
        op: &mut dyn FnMut(DrainOp) -> bool,
    ) -> bool {
        let mut geometry_dirty = plan.geometry_dirty;
        if let Some(vis) = plan.visibility {
            match vis {
                Visibility::Show(_) => {
                    if !self.visible {
                        self.visible = true;
                        op(DrainOp::SetLiveVisible(true));
                        out.became_visible = true;
                        out.changed = true;
                        geometry_dirty = true;
                    }
                    if !self.available_notified {
                        self.available_notified = true;
                        if op(DrainOp::NotifyAvailable) {
                            out.changed = true;
                        }
                    }
                }
                Visibility::Hide(_) => {
                    if self.visible {
                        self.visible = false;
                        op(DrainOp::SetLiveVisible(false));
                        out.became_hidden = true;
                        out.changed = true;
                    }
                    op(DrainOp::CancelPresented);
                    op(DrainOp::FlushHidden);
                }
            }
        } else if !self.visible {
            op(DrainOp::FlushHidden);
        }
        if self.visible && had_waiters {
            out.changed = true;
        }
        if let Some(key_req) = plan.keys {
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
        geometry_dirty
    }
}

type AfterCommitted<T> = Box<dyn FnOnce(&mut T, crate::CommittedOutcome, &mut Tx) + Send>;

#[inline(never)]
fn discard_presented<T: 'static>(rt: &mut SplitRuntime<T>, items: Vec<crate::overlay::AfterPresented<T>>) {
    for f in items {
        rt.update(|s, tx| f(s, crate::PresentedOutcome::Discarded, tx));
    }
}

#[inline(never)]
fn fail_committed<T: 'static>(rt: &mut SplitRuntime<T>, items: Vec<AfterCommitted<T>>) {
    for f in items {
        rt.update(|s, tx| f(s, crate::CommittedOutcome::NotCommitted, tx));
    }
}

struct TypedInCanvasOverlay<T: 'static> {
    state: OverlayState,
    shared: Arc<Shared<T>>,
    on_availability: Option<fn(&mut T, Availability, &mut Tx)>,
    on_outside_press: Option<fn(&mut T, PointerButton, &mut Tx)>,
    on_outside_press_detail: Option<fn(&mut T, crate::OutsidePress, &mut Tx)>,
    on_placement: Option<fn(&mut T, crate::ResolvedPlacement, &mut Tx)>,
    last_reported_placement: Option<((f32, f32), (f32, f32))>,
    setup: Option<fn(&mut T, Waker)>,
    rt: SplitRuntime<T>,
    pending_presented: Vec<crate::overlay::AfterPresented<T>>,
    pending_committed: Vec<AfterCommitted<T>>,
}

impl<T: 'static> TypedInCanvasOverlay<T> {
    fn sync_rect(&mut self, canvas: (f32, f32), pointer: Option<(f32, f32)>, scale: f32) -> bool {
        let moved = self.state.sync_rect(self.rt.core_mut(), canvas, pointer, scale);
        if let Some(hook) = self.on_placement {
            let r = self.state.rect;
            let key = ((r[0], r[1]), (r[2], r[3]));
            let skip = match self.last_reported_placement {
                Some(prev) if prev == key => true,
                Some((_, prev_size)) => {
                    matches!(self.state.options.placement, Some(crate::OverlayPlacement::FollowPointer { .. }))
                        && prev_size == key.1
                }
                None => false,
            };
            self.last_reported_placement = Some(key);
            if !skip {
                let ptr = if self.state.options.placement.is_some_and(|p| p.pointer_offset().is_some()) {
                    pointer.filter(|(x, y)| x.is_finite() && y.is_finite())
                } else {
                    None
                };
                let placed = crate::ResolvedPlacement { origin: key.0, size: key.1, pointer: ptr };
                self.rt.update(|s, tx| hook(s, placed, tx));
            }
        }
        moved
    }

    fn close_queues(&mut self) {
        let u = crate::sync::lock_unpoisoned(&self.shared.updates).close();
        let h = crate::sync::lock_unpoisoned(&self.shared.after_hidden).close();
        let p = crate::sync::lock_unpoisoned(&self.shared.after_presented).close();
        let c = crate::sync::lock_unpoisoned(&self.shared.after_committed).close();
        drop((u, h));
        self.shared.core.closed.store(true, Ordering::Release);
        discard_presented(&mut self.rt, std::mem::take(&mut self.pending_presented));
        discard_presented(&mut self.rt, p);
        fail_committed(&mut self.rt, std::mem::take(&mut self.pending_committed));
        fail_committed(&mut self.rt, c);
        self.rt.with_scoped_driver(|core, app| cancel_pending_close_callbacks(core, app));
        self.state.wake = None;
        self.shared.core.finish_close();
    }
}

impl<T: 'static> Drop for TypedInCanvasOverlay<T> {
    fn drop(&mut self) {
        self.close_queues();
    }
}

impl<T: 'static> InCanvasOverlay for TypedInCanvasOverlay<T> {
    fn z_band(&self) -> ZBand { ZBand::for_overlay(self.state.level) }
    fn visible(&self) -> bool { self.state.visible }
    fn rect(&self) -> [f32; 4] { self.state.rect }
    fn keys(&self) -> KeyPolicy { self.state.keys }

    fn accepts_pointer(&self, canvas_pos: (f32, f32)) -> bool {
        self.state.accepts_pointer(self.rt.core(), canvas_pos)
    }

    fn collect_click_through(&self, out: &mut Vec<f32>) -> bool {
        self.state.collect_click_through(self.rt.core(), out)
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
        let caps = self.state.begin_connect(
            &self.shared.core,
            self.rt.core_mut(),
            env,
            wake.clone(),
            live_wake,
            wall_start,
        );
        self.rt.set_live_visible(false);
        let _ = self.sync_rect(canvas, pointer, env.scale);
        if let Some(setup) = self.setup.take() {
            self.rt.in_turn_scope_state(|state| setup(state, wake));
        }
        self.state.finish_connect(caps);
    }

    fn reposition(&mut self, canvas: (f32, f32), pointer: Option<(f32, f32)>, scale: f32) -> bool {
        self.sync_rect(canvas, pointer, scale)
    }

    fn drain(&mut self, canvas: (f32, f32), pointer: Option<(f32, f32)>, scale: f32) -> OverlayDrain {
        let mut out = OverlayDrain::default();
        let Some(plan) = self.state.begin_drain(&self.shared.core, &mut out) else {
            self.close_queues();
            return out;
        };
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
        let (rt, shared, on_avail, pending_p, pending_c) = (
            &mut self.rt,
            &self.shared,
            self.on_availability,
            &mut self.pending_presented,
            &mut self.pending_committed,
        );
        let geometry_dirty = self.state.finish_drain(plan, had_waiters, &mut out, &mut |op| match op {
            DrainOp::SetLiveVisible(v) => {
                rt.set_live_visible(v);
                false
            }
            DrainOp::NotifyAvailable => on_avail.is_some_and(|hook| {
                rt.update(|s, tx| hook(s, Availability::Available, tx));
                true
            }),
            DrainOp::CancelPresented => {
                discard_presented(rt, std::mem::take(pending_p));
                rt.with_scoped_driver(|core, app| core.cancel_after_presented(app));
                false
            }
            DrainOp::FlushHidden => {
                fail_committed(rt, std::mem::take(pending_c));
                let callbacks = crate::sync::lock_unpoisoned(&shared.after_hidden).take();
                for f in callbacks {
                    rt.update(f);
                }
                false
            }
        });
        if geometry_dirty && self.sync_rect(canvas, pointer, scale) {
            out.changed = true;
        }
        out
    }

    fn fire_outside_press(&mut self, button: PointerButton) -> bool {
        if !self.state.visible || (self.on_outside_press.is_none() && self.on_outside_press_detail.is_none()) {
            return false;
        }
        if let Some(hook) = self.on_outside_press {
            self.rt.update(|s, tx| hook(s, button, tx));
        }
        if let Some(hook) = self.on_outside_press_detail {
            let press = crate::OutsidePress { button, position: (0.0, 0.0), display: None };
            self.rt.update(|s, tx| hook(s, press, tx));
        }
        true
    }

    fn mark_presented(&mut self) {
        if !self.state.visible {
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
        if any && let Some(wake) = &self.state.wake {
            wake();
        }
    }

    fn rt(&self) -> &RuntimeCore { self.rt.core() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }

    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_scoped_driver(|core, driver| f(core, driver));
    }

    fn close_now(&mut self) {
        self.state.visible = false;
        self.close_queues();
    }
}
