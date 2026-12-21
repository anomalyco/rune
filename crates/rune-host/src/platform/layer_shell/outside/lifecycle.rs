//! Reconciles per-output catcher lifetimes and applies their Wayland protocol effects.

use rune_wayland::Proxy;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity};

use super::{
    CatcherLayer, CatcherObjects, CatcherSurface, CatcherWireEvent, area_ref,
    create_transparent_buffer, ensure_slot, slot_mut, slot_ref,
};
use crate::platform::layer_shell::{LayerSurface, Over, wayland_layer};
use crate::platform::layer_shell_machine::{outside as outside_machine, placement as placement_machine};

impl LayerSurface {
    /// Permanently tears down all catchers when the owning overlay surface ends or drops.
    #[doc(hidden)] pub fn end_catcher(&mut self) -> bool {
        self.end_catcher_inner(true)
    }

    /// Permanently tears down all catchers; when `sync_seat` is `false`, leaves seat teardown to
    /// the caller's immediate `unregister_seat_surface` so drop ordering is preserved.
    #[doc(hidden)] pub fn end_catcher_inner(&mut self, sync_seat: bool) -> bool {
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
        if sync_seat {
            self.sync_catcher_seat();
        } else {
            self.state.want_catcher_pointer = false;
            self.state.catcher.seat_dirty = false;
        }
        destroyed
    }

    #[doc(hidden)] pub fn reconcile_catcher(&mut self) {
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
        self.state.invalidate_catcher_gestures_on(output);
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
        let wl_layer = wayland_layer(outside_machine::catcher_layer(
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
        self.state.catcher.seat_dirty = true;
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
        self.state.pointer_over.retain(|_, o| *o != Over::Catcher(output));
        if self.state.over == Over::Catcher(output) {
            self.state.pointer_seat = None;
            self.state.sync_over_summary();
        }
        let Some(slot) = slot_mut(&mut self.state.catcher.slots, output) else {
            return false;
        };
        slot.surface = None;
        slot.grown_holes.clear();
        slot.needs_commit = false;
        slot.gestures.clear();
        if let Some(objects) = slot.objects.take() {
            let catcher_id = objects.surface.id().protocol_id();
            self.state.catcher.seat_dirty = true;
            objects.destroy();
            winit::platform::wayland::note_surface_destroyed(self.globals.display, catcher_id);
            return true;
        }
        false
    }

    fn sync_catcher_seat(&mut self) {
        let want = self.state.catcher.has_any_objects();
        let dirty = std::mem::take(&mut self.state.catcher.seat_dirty);
        if want == self.state.want_catcher_pointer && !dirty {
            return;
        }
        self.state.want_catcher_pointer = want;
        let catchers = self.state.catcher.live_surfaces();
        self.globals.update_seat_surface(
            self.seat_token,
            self.state.want_overlay_pointer,
            want,
            self.state.want_keys,
            Some(catchers),
        );
    }
}
