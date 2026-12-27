//! Wayland transparent outside-press catcher surface(s) for a layer-shell overlay.
//!
//! Creates a `wl_surface` / `zwlr_layer_surface_v1` on the overlay's own output (or one per
//! connected `wl_output` when `OverlaySpec::outside_all_outputs(true)` is set), on the
//! overlay's own layer or the fixed `OverlaySpec::outside_layer` override (all four edges
//! anchored, size 0x0, exclusive zone `0` when the overlay resolves to `>= 0` or `-1` when `< 0`,
//! `KeyboardInteractivity::None`, stretched 1x1 transparent pixel via `wp_viewporter` +
//! `wp_single_pixel_buffer_manager_v1` or `wl_shm`, zero GPU texture) whose input region is the
//! catcher's configured size minus caller-supplied holes (overlay's own output only) and edge
//! bands (every output).

mod lifecycle;

use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

use rune_core::fx::FxHashMap;
use rune_wayland::protocol::wl_buffer::WlBuffer;
use rune_wayland::protocol::wl_shm::{self};
use rune_wayland::protocol::wl_shm_pool::WlShmPool;
use rune_wayland::protocol::wl_surface::{self, WlSurface};
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle};
use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, ZwlrLayerSurfaceV1,
};

use super::super::layer_shell_machine::{outside as outside_machine, placement as placement_machine};
use super::globals::OutsidePixelSource;
use super::{Input, LayerSurface, State};
use crate::{OutsideArea, OutsideHoleFrame, WaylandLayer};

/// User data tag distinguishing a catcher's `wl_surface` from the overlay's own surface.
#[doc(hidden)] pub struct CatcherSurface;

/// User data tag identifying a specific catcher's `zwlr_layer_surface_v1` instance across
/// destroy/recreate turns.
#[doc(hidden)] pub struct CatcherLayer(u64);

#[doc(hidden)] pub enum CatcherWireEvent {
    Configure { id: u64, width: u32, height: u32 },
    Closed { id: u64 },
}

/// Live Wayland protocol objects for an active catcher surface on one output.
#[doc(hidden)] pub struct CatcherObjects {
    surface: WlSurface,
    layer: ZwlrLayerSurfaceV1,
    viewport: WpViewport,
    buffer: Option<WlBuffer>,
    exclusive_zone: i32,
}

impl CatcherObjects {
    /// Destroys the catcher strictly viewport and role first, then surface and buffer.
    fn destroy(mut self) {
        self.viewport.destroy();
        self.layer.destroy();
        self.surface.destroy();
        if let Some(buffer) = self.buffer.take() {
            buffer.destroy();
        }
    }
}

/// Per-output catcher lifecycle, gesture, and protocol state.
#[doc(hidden)] pub struct CatcherSlot {
    output: u32,
    id: u64,
    lifecycle: outside_machine::LifecycleState,
    gestures: FxHashMap<u32, outside_machine::GestureState>,
    surface: Option<WlSurface>,
    objects: Option<CatcherObjects>,
    grown_holes: Vec<[i32; 4]>,
    needs_commit: bool,
}

impl CatcherSlot {
    fn new(output: u32) -> Self {
        Self {
            output,
            id: 0,
            lifecycle: outside_machine::LifecycleState::Inactive,
            gestures: FxHashMap::default(),
            surface: None,
            objects: None,
            grown_holes: Vec::new(),
            needs_commit: false,
        }
    }
}

fn slot_ref(slots: &[CatcherSlot], output: u32) -> Option<&CatcherSlot> {
    slots.iter().find(|s| s.output == output)
}

fn slot_mut(slots: &mut [CatcherSlot], output: u32) -> Option<&mut CatcherSlot> {
    slots.iter_mut().find(|s| s.output == output)
}

fn ensure_slot(slots: &mut Vec<CatcherSlot>, output: u32) -> &mut CatcherSlot {
    if let Some(idx) = slots.iter().position(|s| s.output == output) {
        &mut slots[idx]
    } else {
        slots.push(CatcherSlot::new(output));
        let last = slots.len() - 1;
        &mut slots[last]
    }
}

fn area_ref(area: Option<&OutsideArea>) -> outside_machine::AreaRef<'_> {
    match area {
        Some(area) => outside_machine::AreaRef {
            holes: area.holes.as_slice(),
            bands: area.bands,
            hole_origin: (0.0, 0.0),
        },
        None => outside_machine::AreaRef::default(),
    }
}

/// Per-`LayerSurface` catcher state stored inside `State`.
#[derive(Default)]
#[doc(hidden)] pub struct CatcherState {
    #[doc(hidden)] pub namespace: Option<String>,
    #[doc(hidden)] pub all_outputs: bool,
    #[doc(hidden)] pub layer_override: Option<WaylandLayer>,
    #[doc(hidden)] pub hole_frame: OutsideHoleFrame,
    #[doc(hidden)] pub overlay_layout: placement_machine::OverlayFrameLayout,
    #[doc(hidden)] pub desired: Option<OutsideArea>,
    #[cfg(debug_assertions)]
    warned_reserve_holes: bool,
    ended: bool,
    next_id: u64,
    slots: Vec<CatcherSlot>,
    closed_outputs: Vec<u32>,
    pending_events: Vec<CatcherWireEvent>,
    pub(super) seat_dirty: bool,
}

impl CatcherState {
    #[doc(hidden)] pub fn touch_owner(&self, seat: u32, id: i32) -> Option<u32> {
        self.slots
            .iter()
            .find_map(|s| s.gestures.get(&seat).is_some_and(|g| g.owns_touch(id)).then_some(s.output))
    }

    #[doc(hidden)] pub fn clear_surfaces(&mut self) {
        for slot in &mut self.slots {
            slot.surface = None;
        }
    }

    pub(super) fn live_surfaces(&self) -> Vec<(WlSurface, u32)> {
        self.slots
            .iter()
            .filter_map(|s| s.surface.as_ref().map(|surf| (surf.clone(), s.output)))
            .collect()
    }

    fn output_for_id(&self, id: u64) -> Option<u32> {
        self.slots.iter().find_map(|s| (s.objects.is_some() && s.id == id).then_some(s.output))
    }

    fn has_any_objects(&self) -> bool {
        self.slots.iter().any(|s| s.objects.is_some())
    }

    fn suppress_output(&mut self, output: u32) {
        if !self.all_outputs {
            self.desired = None;
        } else if !self.closed_outputs.contains(&output) {
            self.closed_outputs.push(output);
        }
    }

    fn remove_inactive_slot(&mut self, output: u32) {
        self.slots.retain(|s| s.output != output || s.lifecycle.has_surface() || s.objects.is_some());
    }
}

impl Dispatch<WlSurface, CatcherSurface> for State {
    fn event(_: &mut Self, _: &WlSurface, _: wl_surface::Event, _: &CatcherSurface, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwlrLayerSurfaceV1, CatcherLayer> for State {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        &CatcherLayer(id): &CatcherLayer,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, width, height } => {
                layer.ack_configure(serial);
                state.catcher.pending_events.push(CatcherWireEvent::Configure { id, width, height });
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.catcher.pending_events.push(CatcherWireEvent::Closed { id });
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, ()> for State {
    fn event(_: &mut Self, _: &WlBuffer, _: <WlBuffer as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlShmPool, ()> for State {
    fn event(_: &mut Self, _: &WlShmPool, _: <WlShmPool as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl State {
    #[doc(hidden)] pub fn step_catcher_gesture_on(
        &mut self,
        seat: u32,
        output: u32,
        event: outside_machine::GestureEvent,
    ) {
        let Some(slot) = slot_mut(&mut self.catcher.slots, output) else {
            return;
        };
        let gesture = slot.gestures.entry(seat).or_default();
        if let Some(bounds) = slot.lifecycle.mapped_size() {
            let position = gesture.release_pos();
            for effect in outside_machine::step_gesture(gesture, event, bounds, &slot.grown_holes) {
                let outside_machine::GestureEffect::Press(button) = effect;
                self.input.push(Input::OutsidePress(crate::OutsidePress {
                    button,
                    position,
                    display: Some(crate::NativeDisplayId::Wayland(output)),
                }));
            }
        } else {
            for _ in outside_machine::step_gesture(gesture, event, (0, 0), &[]) {}
        }
        if gesture.hover.is_none() && gesture.contact == outside_machine::Contact::Idle {
            slot.gestures.remove(&seat);
        }
    }

    #[doc(hidden)] pub fn step_all_catcher_gestures_for_seat(
        &mut self,
        seat: u32,
        event: outside_machine::GestureEvent,
    ) {
        for slot in &mut self.catcher.slots {
            let Some(gesture) = slot.gestures.get_mut(&seat) else { continue };
            let (bounds, holes) = match slot.lifecycle.mapped_size() {
                Some(bounds) => (bounds, slot.grown_holes.as_slice()),
                None => ((0, 0), &[][..]),
            };
            let position = gesture.release_pos();
            let output = slot.output;
            for effect in outside_machine::step_gesture(gesture, event, bounds, holes) {
                let outside_machine::GestureEffect::Press(button) = effect;
                self.input.push(Input::OutsidePress(crate::OutsidePress {
                    button,
                    position,
                    display: Some(crate::NativeDisplayId::Wayland(output)),
                }));
            }
            if gesture.hover.is_none() && gesture.contact == outside_machine::Contact::Idle {
                slot.gestures.remove(&seat);
            }
        }
    }

    #[doc(hidden)] pub fn invalidate_catcher_gestures_on(&mut self, output: u32) {
        let Some(slot) = slot_mut(&mut self.catcher.slots, output) else { return };
        let (bounds, holes) = match slot.lifecycle.mapped_size() {
            Some(bounds) => (bounds, slot.grown_holes.as_slice()),
            None => ((0, 0), &[][..]),
        };
        slot.gestures.retain(|_, gesture| {
            for _ in outside_machine::step_gesture(gesture, outside_machine::GestureEvent::Invalidate, bounds, holes) {}
            gesture.hover.is_some() || gesture.contact != outside_machine::Contact::Idle
        });
    }
}

#[allow(unsafe_code)]
fn create_transparent_shm_fd() -> Option<OwnedFd> {
    let name = c"rune-outside-catcher";
    // SAFETY: `memfd_create` creates a fresh anonymous close-on-exec memory fd.
    let raw = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw` is a freshly created descriptor owned by `fd`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: extending a fresh anonymous memfd to 4 bytes zero-fills it (transparent ARGB8888).
    if unsafe { libc::ftruncate(fd.as_raw_fd(), 4) } != 0 {
        return None;
    }
    Some(fd)
}

fn create_transparent_buffer(source: OutsidePixelSource, qh: &QueueHandle<State>) -> Option<WlBuffer> {
    match source {
        OutsidePixelSource::SinglePixel(manager) => {
            Some(manager.create_u32_rgba_buffer(0, 0, 0, 0, qh, ()))
        }
        OutsidePixelSource::Shm(shm) => {
            let fd = create_transparent_shm_fd()?;
            let pool = shm.create_pool(fd.as_fd(), 4, qh, ());
            let buffer = pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Argb8888, qh, ());
            // Per Wayland wl_shm_pool.destroy, buffers created from the pool remain valid after
            // the pool is destroyed, keeping the standing object count to four.
            pool.destroy();
            Some(buffer)
        }
    }
}

impl LayerSurface {
    /// Installs the catcher namespace and optional active area with default single-output and
    /// overlay-layer settings.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn configure_outside(&mut self, namespace: String, area: Option<OutsideArea>) {
        self.configure_outside_with(namespace, area, false, None, OutsideHoleFrame::Catcher);
    }

    /// Installs the catcher namespace, optional active area, all-outputs coverage, optional fixed
    /// `WaylandLayer` override, and hole coordinate frame from `OverlaySpec`.
    pub fn configure_outside_with(
        &mut self,
        namespace: String,
        area: Option<OutsideArea>,
        all_outputs: bool,
        layer: Option<WaylandLayer>,
        hole_frame: OutsideHoleFrame,
    ) {
        self.state.catcher.namespace = Some(namespace);
        self.state.catcher.all_outputs = all_outputs;
        self.state.catcher.layer_override = layer;
        self.state.catcher.hole_frame = hole_frame;
        self.set_outside(area);
    }

    /// True when the compositor advertises `wp_viewporter` and either
    /// `wp_single_pixel_buffer_manager_v1` or `wl_shm`. Reads the registry without binding.
    pub fn supports_outside(&self) -> bool {
        self.globals.has_outside_catcher_protocols()
    }

    /// Sets or clears the active outside-press catcher area. Updating holes or edge bands on a
    /// mapped catcher commits only the affected catcher surface(s) and preserves an in-flight
    /// press outside the new exclusions; `None` destroys all catchers.
    pub fn set_outside(&mut self, area: Option<OutsideArea>) {
        if area.is_none() || self.state.catcher.desired.is_none() {
            self.state.catcher.closed_outputs.clear();
        }
        self.state.catcher.desired = area;
        self.reconcile_catcher();
    }

    fn overlay_exclusive_zone(&self) -> i32 {
        self.layer_config.exclusive_zone.resolve(self.options.placement)
    }

    fn desired_catcher_exclusive_zone(&self) -> i32 {
        outside_machine::catcher_exclusive_zone(self.overlay_exclusive_zone())
    }

    fn hole_context(&self, overlay_output: Option<u32>, overlay_exclusive_zone: i32) -> placement_machine::CatcherHoleContext {
        placement_machine::CatcherHoleContext {
            frame: self.state.catcher.hole_frame,
            layout: self.state.catcher.overlay_layout,
            overlay_exclusive_zone,
            overlay_output,
        }
    }

    #[cfg(debug_assertions)]
    fn maybe_warn_reserve_holes(&mut self, overlay_exclusive_zone: i32) {
        let catcher = &mut self.state.catcher;
        let Some(desired) = catcher.desired.as_ref() else { return };
        if placement_machine::take_reserve_holes_warning(
            &mut catcher.warned_reserve_holes,
            catcher.hole_frame,
            overlay_exclusive_zone,
            &desired.holes,
        ) {
            let ns = catcher.namespace.as_deref().unwrap_or(&self.namespace);
            eprintln!("rune: outside catcher '{ns}': ignoring OutsideHoleFrame::Overlay holes under ExclusiveZone::Reserve({overlay_exclusive_zone}); bands still apply");
        }
    }

    /// Stages `set_layer` on every live v2+ catcher unless pinned by `outside_layer`.
    /// Caller commits pending catcher state via [`Self::commit_catcher`].
    #[doc(hidden)] pub fn stage_catcher_layer(&mut self, overlay_layer: WaylandLayer) -> bool {
        if !outside_machine::catcher_follows_overlay_layer(self.state.catcher.layer_override) {
            return false;
        }
        let wl_layer = super::wayland_layer(overlay_layer);
        let mut dirty = false;
        for slot in &mut self.state.catcher.slots {
            if let Some(objects) = &slot.objects
                && objects.layer.version() >= 2
            {
                objects.layer.set_layer(wl_layer);
                slot.needs_commit = true;
                dirty = true;
            }
        }
        dirty
    }

    /// Stages `set_exclusive_zone` on every live catcher whose resolved zone changed.
    /// Caller commits pending catcher state via [`Self::commit_catcher`].
    #[doc(hidden)] pub fn stage_catcher_exclusive_zone(&mut self) -> bool {
        let zone = self.desired_catcher_exclusive_zone();
        let mut dirty = false;
        for slot in &mut self.state.catcher.slots {
            if let Some(objects) = &mut slot.objects
                && objects.exclusive_zone != zone
            {
                objects.exclusive_zone = zone;
                objects.layer.set_exclusive_zone(zone);
                slot.needs_commit = true;
                dirty = true;
            }
        }
        dirty
    }

    /// Commits pending role state on every dirty catcher surface and flushes once.
    #[doc(hidden)] pub fn commit_catcher(&mut self) {
        let mut committed = false;
        for slot in &mut self.state.catcher.slots {
            if slot.needs_commit {
                slot.needs_commit = false;
                if let Some(objects) = &slot.objects {
                    objects.surface.commit();
                    committed = true;
                }
            }
        }
        if committed {
            self.flush_checked();
        }
    }

    /// Recomputes overlay-local holes (coalescing any staged layer/zone update into the region
    /// commit) and commits any remaining dirty catcher surfaces.
    #[doc(hidden)] pub fn finish_catcher_config_update(&mut self, staged_dirty: bool) {
        if self.state.catcher.hole_frame == OutsideHoleFrame::Overlay {
            self.reconcile_catcher();
        }
        if staged_dirty {
            self.commit_catcher();
        }
    }

    /// Records new overlay layer geometry and refreshes mapped catchers under `Overlay` hole frame.
    #[doc(hidden)] pub fn on_overlay_placed(&mut self, geom: placement_machine::LayerGeometry) {
        self.state.catcher.overlay_layout.record_place(geom);
        if self.state.catcher.hole_frame == OutsideHoleFrame::Overlay {
            self.reconcile_catcher();
        }
    }
}
