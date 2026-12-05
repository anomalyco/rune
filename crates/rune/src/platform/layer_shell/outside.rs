//! Wayland transparent outside-press catcher surface for a layer-shell overlay.
//!
//! Creates a second `wl_surface` / `zwlr_layer_surface_v1` on the overlay's own output and
//! layer (all four edges anchored, size 0x0, exclusive zone `0` when the overlay resolves to
//! `>= 0` or `-1` when `< 0`, `KeyboardInteractivity::None`, stretched 1x1 transparent pixel via
//! `wp_viewporter` + `wp_single_pixel_buffer_manager_v1` or `wl_shm`, zero GPU texture) whose
//! input region is the catcher's configured size minus caller-supplied holes and edge bands.

use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_shm::{self};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
};

use super::super::layer_shell_machine::outside as outside_machine;
use super::globals::OutsidePixelSource;
use super::{Input, LayerSurface, Over, State};
use crate::OutsideArea;

/// User data tag distinguishing the catcher's `wl_surface` from the overlay's own surface.
pub(super) struct CatcherSurface;

/// User data tag distinguishing the catcher's `zwlr_layer_surface_v1` from the overlay's own role.
pub(super) struct CatcherLayer;

pub(super) enum CatcherWireEvent {
    Configure { width: u32, height: u32 },
    Closed,
}

/// Live Wayland protocol objects for an active catcher surface.
pub(super) struct CatcherObjects {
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

fn area_ref(area: Option<&OutsideArea>) -> outside_machine::AreaRef<'_> {
    match area {
        Some(area) => outside_machine::AreaRef { holes: area.holes.as_slice(), bands: area.bands },
        None => outside_machine::AreaRef::default(),
    }
}

/// Per-`LayerSurface` catcher state stored inside `State`.
#[derive(Default)]
pub(super) struct CatcherState {
    pub(super) namespace: Option<String>,
    pub(super) desired: Option<OutsideArea>,
    pub(super) lifecycle: outside_machine::LifecycleState,
    pub(super) gesture: outside_machine::GestureState,
    pub(super) surface: Option<WlSurface>,
    objects: Option<CatcherObjects>,
    pending_events: Vec<CatcherWireEvent>,
    grown_holes: Vec<[i32; 4]>,
}

impl Dispatch<WlSurface, CatcherSurface> for State {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &CatcherSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, CatcherLayer> for State {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &CatcherLayer,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, width, height } => {
                layer.ack_configure(serial);
                state.catcher.pending_events.push(CatcherWireEvent::Configure { width, height });
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.catcher.pending_events.push(CatcherWireEvent::Closed);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: <WlBuffer as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShmPool, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: <WlShmPool as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl State {
    pub(super) fn step_catcher_gesture(&mut self, event: outside_machine::GestureEvent) {
        let Some(bounds) = self.catcher.lifecycle.mapped_size() else {
            let _ = outside_machine::step_gesture(&mut self.catcher.gesture, event, (0, 0), &[]);
            return;
        };
        for effect in outside_machine::step_gesture(
            &mut self.catcher.gesture,
            event,
            bounds,
            &self.catcher.grown_holes,
        ) {
            let outside_machine::GestureEffect::Press(button) = effect;
            self.input.push(Input::OutsidePress(button));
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
    /// Installs the catcher namespace and optional active area from `ConfiguredOverlay::outside`.
    pub fn configure_outside(&mut self, namespace: String, area: Option<OutsideArea>) {
        self.state.catcher.namespace = Some(namespace);
        self.set_outside(area);
    }

    /// True when the compositor advertises `wp_viewporter` and either
    /// `wp_single_pixel_buffer_manager_v1` or `wl_shm`. Reads the registry without binding.
    pub fn supports_outside(&self) -> bool {
        self.globals.has_outside_catcher_protocols()
    }

    /// Sets or clears the active outside-press catcher area. Updating holes or edge bands on a
    /// mapped catcher commits only the catcher surface and preserves an in-flight press outside
    /// the new exclusions; `None` destroys the catcher.
    pub fn set_outside(&mut self, area: Option<OutsideArea>) {
        self.state.catcher.desired = area;
        self.reconcile_catcher();
    }

    fn desired_catcher_exclusive_zone(&self) -> i32 {
        outside_machine::catcher_exclusive_zone(
            self.layer_config.exclusive_zone.resolve(self.options.placement),
        )
    }

    /// Stages `set_layer` on the catcher when its `zwlr_layer_surface_v1` supports v2+.
    /// Caller commits pending catcher state via [`Self::commit_catcher`].
    pub(super) fn stage_catcher_layer(&mut self, layer: Layer) -> bool {
        if let Some(objects) = &self.state.catcher.objects
            && objects.layer.version() >= 2
        {
            objects.layer.set_layer(layer);
            return true;
        }
        false
    }

    /// Stages `set_exclusive_zone` on the catcher when the resolved zone changed.
    /// Caller commits pending catcher state via [`Self::commit_catcher`].
    pub(super) fn stage_catcher_exclusive_zone(&mut self) -> bool {
        let zone = self.desired_catcher_exclusive_zone();
        if let Some(objects) = &mut self.state.catcher.objects
            && objects.exclusive_zone != zone
        {
            objects.exclusive_zone = zone;
            objects.layer.set_exclusive_zone(zone);
            return true;
        }
        false
    }

    /// Commits pending catcher role state and flushes the Wayland connection.
    pub(super) fn commit_catcher(&mut self) {
        let Some(objects) = &self.state.catcher.objects else {
            return;
        };
        objects.surface.commit();
        self.flush_checked();
    }

    /// Updates the catcher's exclusive zone in place when the overlay's resolved zone changed.
    pub(super) fn sync_catcher_exclusive_zone(&mut self) {
        if self.stage_catcher_exclusive_zone() {
            self.commit_catcher();
        }
    }

    /// Permanently tears down the catcher when the owning overlay surface ends or drops.
    pub(super) fn end_catcher(&mut self) -> bool {
        self.state.catcher.pending_events.clear();
        let effects = outside_machine::step_lifecycle(
            &mut self.state.catcher.lifecycle,
            outside_machine::LifecycleEvent::End,
        );
        let mut destroyed = false;
        for effect in effects {
            if matches!(effect, outside_machine::LifecycleEffect::Destroy) {
                self.destroy_catcher_objects();
                destroyed = true;
            }
        }
        if self.state.catcher.objects.is_some() {
            self.destroy_catcher_objects();
            destroyed = true;
        }
        destroyed
    }

    pub(super) fn reconcile_catcher(&mut self) {
        if self.state.readiness.closing() || self.state.readiness.closed() {
            if self.end_catcher() {
                self.flush_checked();
            }
            return;
        }

        let mut sent = false;
        let pending = std::mem::take(&mut self.state.catcher.pending_events);
        for wire_event in pending {
            let effects = match wire_event {
                CatcherWireEvent::Closed => {
                    // Compositor closed the catcher: clear desired area so we do not immediately
                    // spin creating it again on the same turn.
                    self.state.catcher.desired = None;
                    outside_machine::step_lifecycle(
                        &mut self.state.catcher.lifecycle,
                        outside_machine::LifecycleEvent::CatcherClosed,
                    )
                }
                CatcherWireEvent::Configure { width, height } => {
                    let area = area_ref(self.state.catcher.desired.as_ref());
                    outside_machine::step_lifecycle(
                        &mut self.state.catcher.lifecycle,
                        outside_machine::LifecycleEvent::Configure { width, height, area },
                    )
                }
            };
            sent |= self.apply_catcher_effects(effects);
        }

        let area = self
            .state
            .catcher
            .namespace
            .as_ref()
            .and(self.state.catcher.desired.as_ref())
            .map(|area| outside_machine::AreaRef {
                holes: area.holes.as_slice(),
                bands: area.bands,
            });
        let protocols_available = self.globals.has_outside_catcher_protocols();
        let sync_effects = outside_machine::step_lifecycle(
            &mut self.state.catcher.lifecycle,
            outside_machine::LifecycleEvent::Sync {
                overlay_ready: self.state.readiness.is_ready(),
                output: self.state.output.current(),
                area,
                protocols_available,
            },
        );
        sent |= self.apply_catcher_effects(sync_effects);
        if sent {
            self.flush_checked();
        }
    }

    fn apply_catcher_effects(
        &mut self,
        effects: crate::machine::Effects<outside_machine::LifecycleEffect>,
    ) -> bool {
        let mut sent = false;
        for effect in effects {
            match effect {
                outside_machine::LifecycleEffect::Create { output } => {
                    if self.create_catcher(output) {
                        sent = true;
                    } else {
                        let _ = outside_machine::step_lifecycle(
                            &mut self.state.catcher.lifecycle,
                            outside_machine::LifecycleEvent::CatcherClosed,
                        );
                        self.destroy_catcher_objects();
                    }
                }
                outside_machine::LifecycleEffect::Map { width, height, input_rects } => {
                    if self.map_catcher(width, height, &input_rects) {
                        sent = true;
                    } else {
                        let _ = outside_machine::step_lifecycle(
                            &mut self.state.catcher.lifecycle,
                            outside_machine::LifecycleEvent::CatcherClosed,
                        );
                        self.destroy_catcher_objects();
                        sent = true;
                    }
                }
                outside_machine::LifecycleEffect::Resize { width, height, input_rects } => {
                    if let Some(objects) = &self.state.catcher.objects {
                        objects.viewport.set_destination(
                            width.min(i32::MAX as u32) as i32,
                            height.min(i32::MAX as u32) as i32,
                        );
                        self.apply_catcher_region(&objects.surface, &input_rects);
                        objects.surface.commit();
                        let area = area_ref(self.state.catcher.desired.as_ref());
                        self.state.catcher.grown_holes =
                            outside_machine::normalize_area((width, height), area);
                        self.state.step_catcher_gesture(outside_machine::GestureEvent::Invalidate);
                        sent = true;
                    }
                }
                outside_machine::LifecycleEffect::UpdateRegion { input_rects } => {
                    if let Some(objects) = &self.state.catcher.objects {
                        self.apply_catcher_region(&objects.surface, &input_rects);
                        objects.surface.commit();
                        if let Some(size) = self.state.catcher.lifecycle.mapped_size() {
                            let area = area_ref(self.state.catcher.desired.as_ref());
                            self.state.catcher.grown_holes =
                                outside_machine::normalize_area(size, area);
                        }
                        self.state.step_catcher_gesture(outside_machine::GestureEvent::Invalidate);
                        sent = true;
                    }
                }
                outside_machine::LifecycleEffect::Destroy => {
                    self.destroy_catcher_objects();
                    sent = true;
                }
            }
        }
        sent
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
        let surface = self.globals.compositor().create_surface(&qh, CatcherSurface);
        let empty = self.globals.compositor().create_region(&qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        let layer = shell.get_layer_surface(
            &surface,
            Some(&wl_output),
            super::wayland_layer(self.layer_config.layer),
            namespace,
            &qh,
            CatcherLayer,
        );
        let exclusive_zone = self.desired_catcher_exclusive_zone();
        layer.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(exclusive_zone);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        let viewport = viewporter.get_viewport(&surface, &qh, ());
        // Initial bufferless commit; buffer attaches only after the catcher's first configure.
        surface.commit();
        self.state.catcher.surface = Some(surface.clone());
        self.state.catcher.objects = Some(CatcherObjects {
            surface,
            layer,
            viewport,
            buffer: None,
            exclusive_zone,
        });
        self.state.want_catcher_pointer = true;
        if self.seat.is_none() {
            self.seat = self.globals.bind_seat(&qh);
        }
        if let Some(seat) = &self.seat {
            self.state.update_seat(seat, &qh);
        }
        true
    }

    fn map_catcher(&mut self, width: u32, height: u32, input_rects: &[[i32; 4]]) -> bool {
        let Some((_, source)) = self.globals.outside_catcher_globals() else {
            return false;
        };
        let qh = self.queue.handle();
        let Some(buffer) = create_transparent_buffer(source, &qh) else {
            return false;
        };
        let region = self.globals.compositor().create_region(&qh, ());
        for &[x, y, w, h] in input_rects {
            region.add(x, y, w, h);
        }
        let Some(objects) = &mut self.state.catcher.objects else {
            region.destroy();
            buffer.destroy();
            return false;
        };
        objects.surface.attach(Some(&buffer), 0, 0);
        objects.viewport.set_destination(
            width.min(i32::MAX as u32) as i32,
            height.min(i32::MAX as u32) as i32,
        );
        objects.surface.set_input_region(Some(&region));
        region.destroy();
        objects.surface.commit();
        objects.buffer = Some(buffer);
        let area = area_ref(self.state.catcher.desired.as_ref());
        self.state.catcher.grown_holes = outside_machine::normalize_area((width, height), area);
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

    fn destroy_catcher_objects(&mut self) {
        self.state.catcher.surface = None;
        self.state.catcher.grown_holes.clear();
        if self.state.over == Over::Catcher {
            self.state.over = Over::Outside;
        }
        self.state.step_catcher_gesture(outside_machine::GestureEvent::Reset);
        if let Some(objects) = self.state.catcher.objects.take() {
            objects.destroy();
        }
        if self.state.want_catcher_pointer {
            self.state.want_catcher_pointer = false;
            if let Some(seat) = &self.seat {
                self.state.update_seat(seat, &self.queue.handle());
            }
        }
    }
}
