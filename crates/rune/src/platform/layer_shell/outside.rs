//! Wayland transparent outside-press catcher surface(s) for a layer-shell overlay.
//!
//! Creates a `wl_surface` / `zwlr_layer_surface_v1` on the overlay's own output (or one per
//! connected `wl_output` when `ConfiguredOverlay::outside_all_outputs(true)` is set), on the
//! overlay's own layer or the fixed `ConfiguredOverlay::outside_layer` override (all four edges
//! anchored, size 0x0, exclusive zone `0` when the overlay resolves to `>= 0` or `-1` when `< 0`,
//! `KeyboardInteractivity::None`, stretched 1x1 transparent pixel via `wp_viewporter` +
//! `wp_single_pixel_buffer_manager_v1` or `wl_shm`, zero GPU texture) whose input region is the
//! catcher's configured size minus caller-supplied holes (overlay's own output only) and edge
//! bands (every output).

use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_shm::{self};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
};

use super::super::layer_shell_machine::{outside as outside_machine, placement as placement_machine};
use super::globals::OutsidePixelSource;
use super::{Input, LayerSurface, Over, State};
use crate::{OutsideArea, OutsideHoleFrame, WaylandLayer};

/// User data tag distinguishing a catcher's `wl_surface` from the overlay's own surface.
pub(super) struct CatcherSurface;

/// User data tag identifying a specific catcher's `zwlr_layer_surface_v1` instance across
/// destroy/recreate turns.
pub(super) struct CatcherLayer(u64);

pub(super) enum CatcherWireEvent {
    Configure { id: u64, width: u32, height: u32 },
    Closed { id: u64 },
}

/// Live Wayland protocol objects for an active catcher surface on one output.
struct CatcherObjects {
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
struct CatcherSlot {
    output: u32,
    id: u64,
    lifecycle: outside_machine::LifecycleState,
    gesture: outside_machine::GestureState,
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
            gesture: outside_machine::GestureState::default(),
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
pub(super) struct CatcherState {
    pub(super) namespace: Option<String>,
    pub(super) all_outputs: bool,
    pub(super) layer_override: Option<WaylandLayer>,
    pub(super) hole_frame: OutsideHoleFrame,
    pub(super) overlay_layout: placement_machine::OverlayFrameLayout,
    pub(super) desired: Option<OutsideArea>,
    #[cfg(debug_assertions)]
    warned_reserve_holes: bool,
    ended: bool,
    next_id: u64,
    slots: Vec<CatcherSlot>,
    closed_outputs: Vec<u32>,
    pending_events: Vec<CatcherWireEvent>,
}

impl CatcherState {
    pub(super) fn output_for_surface(&self, surface: &WlSurface) -> Option<u32> {
        self.slots
            .iter()
            .find_map(|s| (s.surface.as_ref() == Some(surface)).then_some(s.output))
    }

    pub(super) fn touch_owner(&self, id: i32) -> Option<u32> {
        self.slots.iter().find_map(|s| s.gesture.owns_touch(id).then_some(s.output))
    }

    pub(super) fn clear_surfaces(&mut self) {
        for slot in &mut self.slots {
            slot.surface = None;
        }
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
    pub(super) fn step_catcher_gesture_on(
        &mut self,
        output: u32,
        event: outside_machine::GestureEvent,
    ) {
        let Some(slot) = slot_mut(&mut self.catcher.slots, output) else {
            return;
        };
        let Some(bounds) = slot.lifecycle.mapped_size() else {
            for _ in outside_machine::step_gesture(&mut slot.gesture, event, (0, 0), &[]) {}
            return;
        };
        for effect in outside_machine::step_gesture(
            &mut slot.gesture,
            event,
            bounds,
            &slot.grown_holes,
        ) {
            let outside_machine::GestureEffect::Press(button) = effect;
            self.input.push(Input::OutsidePress(button));
        }
    }

    pub(super) fn step_all_catcher_gestures(&mut self, event: outside_machine::GestureEvent) {
        for slot in &mut self.catcher.slots {
            let (bounds, holes) = match slot.lifecycle.mapped_size() {
                Some(bounds) => (bounds, slot.grown_holes.as_slice()),
                None => ((0, 0), &[][..]),
            };
            for effect in outside_machine::step_gesture(&mut slot.gesture, event, bounds, holes) {
                let outside_machine::GestureEffect::Press(button) = effect;
                self.input.push(Input::OutsidePress(button));
            }
        }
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
    #[cfg(test)]
    pub fn configure_outside(&mut self, namespace: String, area: Option<OutsideArea>) {
        self.configure_outside_with(namespace, area, false, None, OutsideHoleFrame::Catcher);
    }

    /// Installs the catcher namespace, optional active area, all-outputs coverage, optional fixed
    /// `WaylandLayer` override, and hole coordinate frame from `ConfiguredOverlay`.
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
    pub(super) fn stage_catcher_layer(&mut self, overlay_layer: WaylandLayer) -> bool {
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
    pub(super) fn stage_catcher_exclusive_zone(&mut self) -> bool {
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
    pub(super) fn commit_catcher(&mut self) {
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
    pub(super) fn finish_catcher_config_update(&mut self, staged_dirty: bool) {
        if self.state.catcher.hole_frame == OutsideHoleFrame::Overlay {
            self.reconcile_catcher();
        }
        if staged_dirty {
            self.commit_catcher();
        }
    }

    /// Records new overlay layer geometry and refreshes mapped catchers under `Overlay` hole frame.
    pub(super) fn on_overlay_placed(&mut self, geom: placement_machine::LayerGeometry) {
        self.state.catcher.overlay_layout.record_place(geom);
        if self.state.catcher.hole_frame == OutsideHoleFrame::Overlay {
            self.reconcile_catcher();
        }
    }

    /// Permanently tears down all catchers when the owning overlay surface ends or drops.
    pub(super) fn end_catcher(&mut self) -> bool {
        self.state.catcher.ended = true;
        self.state.catcher.pending_events.clear();
        self.state.catcher.closed_outputs.clear();
        let outputs: Vec<u32> = self.state.catcher.slots.iter().map(|s| s.output).collect();
        let mut destroyed = false;
        for output in outputs {
            if let Some(slot) = slot_mut(&mut self.state.catcher.slots, output) {
                for effect in outside_machine::step_lifecycle(
                    &mut slot.lifecycle,
                    outside_machine::LifecycleEvent::End,
                ) {
                    if matches!(effect, outside_machine::LifecycleEffect::Destroy) {
                        destroyed = true;
                    }
                }
            }
            destroyed |= self.destroy_catcher_slot(output);
        }
        self.state.catcher.slots.clear();
        self.sync_catcher_seat();
        destroyed
    }

    pub(super) fn reconcile_catcher(&mut self) {
        if self.state.catcher.ended
            || self.state.readiness.closing()
            || self.state.readiness.closed()
        {
            if self.end_catcher() {
                self.flush_checked();
            }
            return;
        }

        let overlay_output = self.state.output.current();
        let overlay_exclusive_zone = self.overlay_exclusive_zone();
        #[cfg(debug_assertions)]
        self.maybe_warn_reserve_holes(overlay_exclusive_zone);
        let hole_ctx = self.hole_context(overlay_output, overlay_exclusive_zone);
        let mut sent = false;
        let pending = std::mem::take(&mut self.state.catcher.pending_events);
        for wire_event in pending {
            match wire_event {
                CatcherWireEvent::Closed { id } => {
                    let Some(output) = self.state.catcher.output_for_id(id) else { continue };
                    // Compositor closed this catcher: suppress re-creation for this output so we
                    // do not spin creating it again while leaving sibling outputs untouched.
                    self.state.catcher.suppress_output(output);
                    let effects = slot_mut(&mut self.state.catcher.slots, output).map(|slot| {
                        outside_machine::step_lifecycle(&mut slot.lifecycle, outside_machine::LifecycleEvent::CatcherClosed)
                    });
                    if let Some(effects) = effects {
                        sent |= self.apply_catcher_effects(output, hole_ctx, effects);
                    }
                    self.state.catcher.remove_inactive_slot(output);
                }
                CatcherWireEvent::Configure { id, width, height } => {
                    let Some(output) = self.state.catcher.output_for_id(id) else { continue };
                    let effects = {
                        let catcher = &mut self.state.catcher;
                        let area = outside_machine::area_for_catcher(area_ref(catcher.desired.as_ref()), hole_ctx, output, (width, height));
                        slot_mut(&mut catcher.slots, output).map(|slot| {
                            outside_machine::step_lifecycle(&mut slot.lifecycle, outside_machine::LifecycleEvent::Configure { width, height, area })
                        })
                    };
                    if let Some(effects) = effects {
                        sent |= self.apply_catcher_effects(output, hole_ctx, effects);
                    }
                    self.state.catcher.remove_inactive_slot(output);
                }
            }
        }

        let overlay_ready = self.state.readiness.is_ready();
        let has_active_area =
            self.state.catcher.namespace.is_some() && self.state.catcher.desired.is_some();
        let protocols_available = self.globals.has_outside_catcher_protocols();
        let connected = if self.state.catcher.all_outputs && overlay_ready && has_active_area {
            self.globals.output_ids()
        } else {
            Vec::new()
        };
        let targets = if overlay_ready && has_active_area {
            outside_machine::target_outputs(
                self.state.catcher.all_outputs,
                overlay_output,
                &connected,
            )
        } else {
            Vec::new()
        };
        self.state.catcher.closed_outputs.retain(|id| targets.contains(id));

        let existing: Vec<u32> = self.state.catcher.slots.iter().map(|s| s.output).collect();
        for output in existing {
            if !targets.contains(&output) || self.state.catcher.closed_outputs.contains(&output) {
                let effects = slot_mut(&mut self.state.catcher.slots, output).map(|slot| {
                    outside_machine::step_lifecycle(
                        &mut slot.lifecycle,
                        outside_machine::LifecycleEvent::Sync {
                            overlay_ready: false,
                            output: None,
                            area: None,
                            protocols_available,
                        },
                    )
                });
                if let Some(effects) = effects {
                    sent |= self.apply_catcher_effects(output, hole_ctx, effects);
                }
                self.state.catcher.remove_inactive_slot(output);
            }
        }

        for output in targets {
            if self.state.catcher.closed_outputs.contains(&output) { continue; }
            let effects = {
                let catcher = &mut self.state.catcher;
                let slot = ensure_slot(&mut catcher.slots, output);
                let catcher_size = slot.lifecycle.mapped_size().unwrap_or((0, 0));
                let area = catcher.desired.as_ref().map(|desired| {
                    outside_machine::area_for_catcher(area_ref(Some(desired)), hole_ctx, output, catcher_size)
                });
                outside_machine::step_lifecycle(
                    &mut slot.lifecycle,
                    outside_machine::LifecycleEvent::Sync { overlay_ready, output: Some(output), area, protocols_available },
                )
            };
            sent |= self.apply_catcher_effects(output, hole_ctx, effects);
            self.state.catcher.remove_inactive_slot(output);
        }

        self.sync_catcher_seat();
        if sent {
            self.flush_checked();
        }
    }

    fn apply_catcher_effects(
        &mut self,
        output: u32,
        hole_ctx: placement_machine::CatcherHoleContext,
        effects: crate::machine::Effects<outside_machine::LifecycleEffect>,
    ) -> bool {
        let mut sent = false;
        for effect in effects {
            match effect {
                outside_machine::LifecycleEffect::Create { output: target } => {
                    if self.create_catcher(target) {
                        sent = true;
                    } else {
                        self.abort_catcher_slot(target, false);
                    }
                }
                outside_machine::LifecycleEffect::Map { width, height, input_rects } => {
                    if self.map_catcher(output, hole_ctx, width, height, &input_rects) {
                        sent = true;
                    } else {
                        self.abort_catcher_slot(output, true);
                        sent = true;
                    }
                }
                outside_machine::LifecycleEffect::Resize { width, height, input_rects } => {
                    if let Some(objects) = slot_ref(&self.state.catcher.slots, output).and_then(|s| s.objects.as_ref()) {
                        objects.viewport.set_destination(width.min(i32::MAX as u32) as i32, height.min(i32::MAX as u32) as i32);
                        self.apply_catcher_region(&objects.surface, &input_rects);
                        objects.surface.commit();
                        self.refresh_slot_exclusions(output, hole_ctx, (width, height));
                        sent = true;
                    }
                }
                outside_machine::LifecycleEffect::UpdateRegion { input_rects } => {
                    if let Some(objects) = slot_ref(&self.state.catcher.slots, output).and_then(|s| s.objects.as_ref()) {
                        self.apply_catcher_region(&objects.surface, &input_rects);
                        objects.surface.commit();
                        if let Some(size) = slot_ref(&self.state.catcher.slots, output).and_then(|s| s.lifecycle.mapped_size()) {
                            self.refresh_slot_exclusions(output, hole_ctx, size);
                        }
                        sent = true;
                    }
                }
                outside_machine::LifecycleEffect::Destroy => {
                    self.destroy_catcher_slot(output);
                    sent = true;
                }
            }
        }
        sent
    }

    fn abort_catcher_slot(&mut self, output: u32, suppress: bool) {
        if suppress { self.state.catcher.suppress_output(output); }
        if let Some(slot) = slot_mut(&mut self.state.catcher.slots, output) {
            for _ in outside_machine::step_lifecycle(&mut slot.lifecycle, outside_machine::LifecycleEvent::CatcherClosed) {}
        }
        self.destroy_catcher_slot(output);
    }

    fn refresh_slot_exclusions(&mut self, output: u32, hole_ctx: placement_machine::CatcherHoleContext, size: (u32, u32)) {
        let catcher = &mut self.state.catcher;
        let area = outside_machine::area_for_catcher(area_ref(catcher.desired.as_ref()), hole_ctx, output, size);
        if let Some(slot) = slot_mut(&mut catcher.slots, output) {
            slot.needs_commit = false;
            slot.grown_holes = outside_machine::normalize_area(size, area);
        }
        self.state.step_catcher_gesture_on(output, outside_machine::GestureEvent::Invalidate);
    }

    fn create_catcher(&mut self, output_id: u32) -> bool {
        let Some(namespace) = self.state.catcher.namespace.clone() else {
            return false;
        };
        let Some((viewporter, _)) = self.globals.outside_catcher_globals() else {
            return false;
        };
        let Some(shell) = self.globals.layer_shell() else {
            return false;
        };
        let Some(wl_output) = self.globals.output(output_id) else {
            return false;
        };
        let qh = self.queue.handle();
        let id = self.state.catcher.next_id;
        self.state.catcher.next_id = self.state.catcher.next_id.wrapping_add(1);
        let surface = self.globals.compositor().create_surface(&qh, CatcherSurface);
        let empty = self.globals.compositor().create_region(&qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        let wl_layer = super::wayland_layer(outside_machine::catcher_layer(
            self.layer_config.layer,
            self.state.catcher.layer_override,
        ));
        let layer = shell.get_layer_surface(
            &surface,
            Some(&wl_output),
            wl_layer,
            namespace,
            &qh,
            CatcherLayer(id),
        );
        let exclusive_zone = self.desired_catcher_exclusive_zone();
        layer.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(exclusive_zone);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        let viewport = viewporter.get_viewport(&surface, &qh, ());
        // Initial bufferless commit; buffer attaches only after the catcher's first configure.
        surface.commit();
        let slot = ensure_slot(&mut self.state.catcher.slots, output_id);
        slot.id = id;
        slot.surface = Some(surface.clone());
        slot.objects = Some(CatcherObjects {
            surface,
            layer,
            viewport,
            buffer: None,
            exclusive_zone,
        });
        slot.needs_commit = false;
        true
    }

    fn map_catcher(
        &mut self,
        output_id: u32,
        hole_ctx: placement_machine::CatcherHoleContext,
        width: u32,
        height: u32,
        input_rects: &[[i32; 4]],
    ) -> bool {
        let Some((_, source)) = self.globals.outside_catcher_globals() else { return false };
        let qh = self.queue.handle();
        let Some(buffer) = create_transparent_buffer(source, &qh) else { return false };
        let region = self.globals.compositor().create_region(&qh, ());
        for &[x, y, w, h] in input_rects {
            region.add(x, y, w, h);
        }
        let catcher = &mut self.state.catcher;
        let area = outside_machine::area_for_catcher(area_ref(catcher.desired.as_ref()), hole_ctx, output_id, (width, height));
        let Some(slot) = slot_mut(&mut catcher.slots, output_id) else {
            region.destroy();
            buffer.destroy();
            return false;
        };
        let Some(objects) = &mut slot.objects else {
            region.destroy();
            buffer.destroy();
            return false;
        };
        objects.surface.attach(Some(&buffer), 0, 0);
        objects.viewport.set_destination(width.min(i32::MAX as u32) as i32, height.min(i32::MAX as u32) as i32);
        objects.surface.set_input_region(Some(&region));
        region.destroy();
        objects.surface.commit();
        objects.buffer = Some(buffer);
        slot.needs_commit = false;
        slot.grown_holes = outside_machine::normalize_area((width, height), area);
        true
    }

    fn apply_catcher_region(&self, surface: &WlSurface, input_rects: &[[i32; 4]]) {
        let qh = self.queue.handle();
        let region = self.globals.compositor().create_region(&qh, ());
        for &[x, y, w, h] in input_rects {
            region.add(x, y, w, h);
        }
        surface.set_input_region(Some(&region));
        region.destroy();
    }

    fn destroy_catcher_slot(&mut self, output: u32) -> bool {
        if self.state.over == Over::Catcher(output) {
            self.state.over = Over::Outside;
        }
        let Some(slot) = slot_mut(&mut self.state.catcher.slots, output) else {
            return false;
        };
        slot.surface = None;
        slot.grown_holes.clear();
        slot.needs_commit = false;
        for _ in outside_machine::step_gesture(
            &mut slot.gesture,
            outside_machine::GestureEvent::Reset,
            (0, 0),
            &[],
        ) {}
        if let Some(objects) = slot.objects.take() {
            objects.destroy();
            return true;
        }
        false
    }

    fn sync_catcher_seat(&mut self) {
        let want = self.state.catcher.has_any_objects();
        if want == self.state.want_catcher_pointer {
            return;
        }
        self.state.want_catcher_pointer = want;
        if want && self.seat.is_none() {
            self.seat = self.globals.bind_seat(&self.queue.handle());
        }
        if let Some(seat) = &self.seat {
            self.state.update_seat(seat, &self.queue.handle());
        }
    }
}
