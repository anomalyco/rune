//! Display-free simulated [`PopupBackend`] and headless testing/inspection helpers on
//! [`PopupHost`].
//!
//! Resolves popup placement deterministically via [`PopupPlacement::resolve_in_bounds`] inside
//! caller-supplied logical bounds, routes synthetic pointer/wheel/keyboard/dismiss events through
//! the same [`PopupHost`] state machine and input pipeline as native backends, and paints popup
//! trees on the CPU via [`CpuPainter`] for [`PopupHost::capture_popup`] and headless `--snap`
//! compositing.

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use rune_core::fx::FxHashMap;

use crate::frame::capture::FramePixels;
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::runtime::RuntimeCore;
use crate::WindowHandle;

use super::super::super::placement::{PopupPlacement, sanitize_scale_factor};
use super::super::super::types::{
    PopupAnchorRect, PopupFallbackReason, PopupId, PopupInputKind, sanitize_shadow_insets,
};
use super::super::backend::{
    BackendEvent, BackendOpenRequest, PopupBackend, PresentOutcome,
};
#[cfg(not(target_arch = "wasm32"))]
use super::super::expand_surface_rect;

/// Upper bound on a single CPU-captured popup pixel buffer (64 MiB).
const MAX_POPUP_CAPTURE_BYTES: usize = 64 * 1024 * 1024;

/// Default simulated seat identifier.
pub(super) const SIM_SEAT: u32 = 1;

#[derive(Clone, Copy, Debug)]
struct SimPopup {
    parent_popup: Option<PopupId>,
    root_rect: PopupAnchorRect,
    shadow_insets: f32,
    passive: bool,
}

fn sanitize_bounds(bounds: PopupAnchorRect) -> PopupAnchorRect {
    if bounds.is_non_empty() {
        bounds
    } else {
        let x = if bounds.x().is_finite() { bounds.x() } else { 0.0 };
        let y = if bounds.y().is_finite() { bounds.y() } else { 0.0 };
        let w = if bounds.width().is_finite() && bounds.width() > 0.0 {
            bounds.width()
        } else {
            1.0
        };
        let h = if bounds.height().is_finite() && bounds.height() > 0.0 {
            bounds.height()
        } else {
            1.0
        };
        PopupAnchorRect::new(x, y, w, h)
    }
}

/// In-memory [`PopupBackend`] used by [`PopupHost::simulated`], [`PopupHost::bind_simulated`], and
/// headless runs (`App::headless_runtime`, `HeadlessStepper`, and `--snap`).
#[doc(hidden)] pub struct SimulatedBackend {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    host_id: u64,
    pub(super) bounds: PopupAnchorRect,
    next_configure_serial: u32,
    next_input_serial: u32,
    pub(super) last_input_serial: (u32, u32, PopupInputKind),
    popups: FxHashMap<PopupId, SimPopup>,
    events: VecDeque<BackendEvent>,
    waker: Option<Rc<dyn Fn()>>,
}

impl SimulatedBackend {
    #[doc(hidden)] pub fn new(host_id: u64, bounds: PopupAnchorRect) -> Self {
        Self {
            host_id,
            bounds: sanitize_bounds(bounds),
            next_configure_serial: 1,
            next_input_serial: 2,
            last_input_serial: (SIM_SEAT, 1, PopupInputKind::Pointer),
            popups: FxHashMap::default(),
            events: VecDeque::new(),
            waker: None,
        }
    }

    fn alloc_configure_serial(&mut self) -> u32 {
        let serial = self.next_configure_serial;
        self.next_configure_serial = self.next_configure_serial.wrapping_add(1).max(1);
        serial
    }

    pub(super) fn alloc_input_serial(&mut self, kind: PopupInputKind) -> u32 {
        let serial = self.next_input_serial;
        self.next_input_serial = self.next_input_serial.wrapping_add(1).max(1);
        self.last_input_serial = (SIM_SEAT, serial, kind);
        serial
    }

    fn parent_origin(&self, parent_popup: Option<PopupId>) -> Result<(f32, f32), PopupFallbackReason> {
        match parent_popup {
            None => Ok((0.0, 0.0)),
            Some(pid) => self
                .popups
                .get(&pid)
                .map(|p| (p.root_rect.x(), p.root_rect.y()))
                .ok_or(PopupFallbackReason::ParentPopupNotMapped),
        }
    }

    fn resolve_for_parent(
        &self,
        parent_popup: Option<PopupId>,
        placement: &PopupPlacement,
        scale_factor: f32,
    ) -> Result<(PopupAnchorRect, PopupAnchorRect), PopupFallbackReason> {
        let (ox, oy) = self.parent_origin(parent_popup)?;
        let local_bounds = PopupAnchorRect::new(
            self.bounds.x() - ox,
            self.bounds.y() - oy,
            self.bounds.width(),
            self.bounds.height(),
        );
        let local_rect = placement.resolve_in_bounds(local_bounds, scale_factor).rect();
        let root_rect = PopupAnchorRect::new(
            ox + local_rect.x(),
            oy + local_rect.y(),
            local_rect.width(),
            local_rect.height(),
        );
        Ok((local_rect, root_rect))
    }

    fn wake(&self) {
        if let Some(waker) = self.waker.as_ref() {
            waker();
        }
    }

    pub(super) fn push_event(&mut self, event: BackendEvent) {
        self.events.push_back(event);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn ingest_headless_inputs(&mut self) {
        use rune_host::app::headless_run::{HeadlessPopupInput, take_headless_popup_inputs};
        for input in take_headless_popup_inputs(self.host_id) {
            match input {
                HeadlessPopupInput::PointerMove { popup_id, x, y } => {
                    let id = PopupId::from_raw(popup_id);
                    if self.popups.contains_key(&id) {
                        self.events.push_back(BackendEvent::PointerMotion { id, x, y });
                    }
                }
                HeadlessPopupInput::PointerLeave { popup_id } => {
                    let id = PopupId::from_raw(popup_id);
                    if self.popups.contains_key(&id) {
                        self.events.push_back(BackendEvent::PointerLeave { id });
                    }
                }
                HeadlessPopupInput::PointerButton { popup_id, x, y, button, pressed } => {
                    let id = PopupId::from_raw(popup_id);
                    if self.popups.contains_key(&id) {
                        let serial = if pressed {
                            self.alloc_input_serial(PopupInputKind::Pointer)
                        } else {
                            self.last_input_serial.1
                        };
                        self.events.push_back(BackendEvent::PointerButton {
                            id,
                            seat: SIM_SEAT,
                            serial,
                            button,
                            pressed,
                            x,
                            y,
                        });
                    }
                }
                HeadlessPopupInput::PointerWheel { popup_id, x, y, wheel } => {
                    let id = PopupId::from_raw(popup_id);
                    if self.popups.contains_key(&id) {
                        self.events.push_back(BackendEvent::PointerWheel { id, x, y, wheel });
                    }
                }
                HeadlessPopupInput::OutsidePointerPress => {
                    let _ = self.alloc_input_serial(PopupInputKind::Pointer);
                    self.events.push_back(BackendEvent::OutsidePointerPress);
                }
            }
        }
    }

    fn publish_snapshot(
        &mut self,
        id: PopupId,
        local_rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) {
        let Some(parent_popup) = self.popups.get(&id).map(|p| p.parent_popup) else {
            return;
        };
        let (ox, oy) = self.parent_origin(parent_popup).unwrap_or((0.0, 0.0));
        let root_rect = PopupAnchorRect::new(
            ox + local_rect.x(),
            oy + local_rect.y(),
            local_rect.width(),
            local_rect.height(),
        );
        let (shadow_insets, passive) = match self.popups.get_mut(&id) {
            Some(entry) => {
                entry.root_rect = root_rect;
                (entry.shadow_insets, entry.passive)
            }
            None => return,
        };
        #[cfg(target_arch = "wasm32")]
        let _ = (scale_factor, rt, shadow_insets, passive);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let bridge = rune_host::app::headless_run::headless_popup_bridge_active();
            let capture = rune_host::app::headless_run::headless_popup_capture_enabled();
            if !bridge && !capture {
                return;
            }
            let Some(rt) = rt else {
                return;
            };
            let surface_rect = expand_surface_rect(root_rect, shadow_insets);
            if bridge {
                rune_host::app::headless_run::publish_headless_popup_surface(
                    self.host_id,
                    id.raw(),
                    root_rect.to_array(),
                    surface_rect.to_array(),
                    passive,
                    rt,
                );
            }
            if capture && let Ok(frame) = paint_popup_core_rgba8(rt, surface_rect, scale_factor) {
                rune_host::app::headless_run::upsert_headless_popup_snapshot(
                    rune_host::app::headless_run::HeadlessPopupSnapshot {
                        host_id: self.host_id,
                        popup_id: id.raw(),
                        surface_rect: surface_rect.to_array(),
                        size_px: (frame.width, frame.height),
                        rgba: frame.rgba,
                    },
                );
            }
        }
    }
}

impl Drop for SimulatedBackend {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        rune_host::app::headless_run::remove_headless_popup_host(self.host_id);
    }
}

impl PopupBackend for SimulatedBackend {
    fn is_supported(&self, _: Option<&WindowHandle>, _: f32) -> bool {
        true
    }

    fn needs_runtime(&self) -> bool {
        true
    }

    fn attach_parent(&mut self, _: &WindowHandle) {}

    fn release_serial_guard(&mut self) {}

    fn set_waker(&mut self, _: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>) {
        self.waker = waker;
    }

    fn peek_input_serial(&self, _: Option<&WindowHandle>) -> Option<(u32, u32, PopupInputKind)> {
        None
    }

    fn latest_input_serial(
        &mut self,
        _: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        Some(self.last_input_serial)
    }

    fn open(
        &mut self,
        _: Option<&WindowHandle>,
        req: BackendOpenRequest<'_>,
    ) -> Result<bool, PopupFallbackReason> {
        let (local_rect, root_rect) =
            self.resolve_for_parent(req.parent_popup, req.placement, req.scale_factor)?;
        let grab_attached = req.grab.is_some();
        self.popups.insert(
            req.id,
            SimPopup {
                parent_popup: req.parent_popup,
                root_rect,
                shadow_insets: sanitize_shadow_insets(req.shadow_insets),
                passive: req.passive,
            },
        );
        let serial = self.alloc_configure_serial();
        self.events.push_back(BackendEvent::Configured {
            id: req.id,
            serial,
            rect: local_rect,
        });
        if grab_attached && !req.passive {
            self.events.push_back(BackendEvent::KeyboardFocus {
                id: req.id,
                focused: true,
            });
        }
        self.wake();
        Ok(grab_attached)
    }

    fn commit_configured(
        &mut self,
        id: PopupId,
        _serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if !self.popups.contains_key(&id) {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        }
        self.publish_snapshot(id, rect, scale_factor, rt);
        Ok(PresentOutcome::Presented)
    }

    fn present_frame(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if !self.popups.contains_key(&id) {
            return Err(PopupFallbackReason::ParentPopupNotMapped);
        }
        self.publish_snapshot(id, rect, scale_factor, rt);
        Ok(PresentOutcome::Presented)
    }

    fn reposition(
        &mut self,
        _: Option<&WindowHandle>,
        id: PopupId,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason> {
        let parent_popup = self
            .popups
            .get(&id)
            .map(|p| p.parent_popup)
            .ok_or(PopupFallbackReason::ParentPopupNotMapped)?;
        let (local_rect, root_rect) =
            self.resolve_for_parent(parent_popup, placement, scale_factor)?;
        if let Some(entry) = self.popups.get_mut(&id) {
            entry.root_rect = root_rect;
        }
        let serial = self.alloc_configure_serial();
        self.events.push_back(BackendEvent::Repositioned { id, token });
        self.events.push_back(BackendEvent::Configured {
            id,
            serial,
            rect: local_rect,
        });
        self.wake();
        Ok(())
    }

    fn set_buffer_scale(&mut self, _: PopupId, _: f32) -> Result<(), PopupFallbackReason> {
        Ok(())
    }

    fn supports_transparency(&self, id: PopupId) -> bool {
        self.popups.contains_key(&id)
    }

    fn effective_shadow_insets(&self, id: PopupId) -> f32 {
        self.popups.get(&id).map_or(0.0, |p| p.shadow_insets)
    }

    fn destroy(&mut self, id: PopupId) {
        self.popups.remove(&id);
        #[cfg(not(target_arch = "wasm32"))]
        rune_host::app::headless_run::remove_headless_popup_snapshot(self.host_id, id.raw());
    }

    fn drain_events(&mut self) -> Vec<BackendEvent> {
        #[cfg(not(target_arch = "wasm32"))]
        self.ingest_headless_inputs();
        self.events.drain(..).collect()
    }

    fn shutdown(&mut self) {
        self.popups.clear();
        self.events.clear();
        self.waker = None;
        #[cfg(not(target_arch = "wasm32"))]
        rune_host::app::headless_run::remove_headless_popup_host(self.host_id);
    }
}

pub(super) fn paint_popup_core_rgba8(
    rt: &mut RuntimeCore,
    surface_rect: PopupAnchorRect,
    scale_factor: f32,
) -> Result<FramePixels, String> {
    let scale = sanitize_scale_factor(scale_factor);
    let wp = (surface_rect.width().max(1.0) * scale).round().max(1.0) as u32;
    let hp = (surface_rect.height().max(1.0) * scale).round().max(1.0) as u32;
    let byte_len = (wp as usize)
        .checked_mul(hp as usize)
        .and_then(|px| px.checked_mul(4))
        .filter(|&n| n <= MAX_POPUP_CAPTURE_BYTES)
        .ok_or_else(|| format!("popup capture size {wp}x{hp} exceeds maximum buffer limit"))?;

    let mut painter = CpuPainter::new(1);
    if rt.text.atlas.has_pending_fills() {
        painter.fill_masks(&mut rt.text.atlas);
    }
    let mut buf = vec![0u8; byte_len];
    let clear = rt.clear_color_for([wp as f32, hp as f32]);
    let mut scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (wp, hp), clear)
        .lcd(false)
        .srgb_blend(rt.srgb_blend())
        .dither(rt.dither())
        .fade_stops(rt.fade_stops())
        .backdrop_filters(rt.backdrop_filters())
        .layer_render_effects(rt.layer_render_effects())
        .effect_backdrops(rt.effect_backdrops())
        .native_surfaces(!rt.surfaces.is_empty())
        .compositor(false)
        .font_smoothing(rt.font_smoothing());
    let spatial_nodes = rt.spatial_nodes();
    if !spatial_nodes.is_empty() {
        scene = scene.spatial_nodes(spatial_nodes);
    }
    let mut target = Target::new(&mut buf, wp, hp);
    let painted = match painter.paint(&scene, &mut target) {
        Ok(_) => Ok(()),
        Err(why) if why.is_degradable() => {
            let degraded = scene.degraded(true);
            painter.paint(&degraded, &mut target).map(|_| ())
        }
        Err(hard) => Err(hard),
    };
    painted.map_err(|why| format!("CPU renderer could not paint popup ({})", why.name()))?;
    painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
    crate::render::surface_alpha::premul_to_straight_rgba(&mut buf, true, false);
    Ok(FramePixels {
        width: wp,
        height: hp,
        scale,
        rgba: Arc::from(buf),
    })
}
