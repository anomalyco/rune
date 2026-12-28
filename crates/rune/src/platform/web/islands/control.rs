use crate::platform::web::app::WebAppExt as _;
use std::sync::atomic::Ordering;

use rune_window::event_loop::EventLoopProxy;

use super::super::{Wake, error, web_math};
use super::IslandManager;

impl IslandManager {
    /// Drains pending device/context losses on mounted islands and emits `GpuDeviceLost` with each
    /// island's window key (ignoring terminal uncaptured errors already reported as `GpuUncapturedError`).
    /// Only clears `shared_webgpu` when the lost device matches the shared WebGPU device, leaving it
    /// intact when an independent island loses its own dedicated device.
    pub(in crate::platform::web) fn drain_lost_devices(&mut self, shared_webgpu: &mut Option<super::super::SharedWebGpu>) {
        let mut failed_ids = Vec::new();
        for slot in &mut self.slots {
            let Some(loss) = slot.lost.borrow_mut().take() else { continue };
            if let super::super::gpu::Loss::SwapchainError(why) = loss {
                let message = format!("The WebGPU canvas swapchain failed ({why}).");
                let on_gpu_fallback = slot.on_gpu_fallback.take();
                slot.fail_gpu_init(&message, on_gpu_fallback);
                failed_ids.push(slot.id);
                continue;
            }
            let (key, matches_shared) = {
                let running = slot.running.borrow();
                let key = running
                    .as_ref()
                    .map(|r| r.window_key.clone())
                    .or_else(|| slot.pending.as_ref().map(|p| p.window_key.clone()));
                let matches_shared = shared_webgpu.as_ref().is_some_and(|shared| {
                    running
                        .as_ref()
                        .and_then(|r| r.draw.gpu())
                        .is_some_and(|side| side.gpu.device == shared.device)
                });
                (key, matches_shared)
            };
            if loss.is_device_loss() && !loss.is_webgl() && matches_shared {
                *shared_webgpu = None;
            }
            if loss.is_device_loss()
                && let Some(r) = &mut *slot.running.borrow_mut()
            {
                let lost_epoch = r.draw.gpu().map(|s| s.gpu.device_key().as_u64());
                r.mark_gpu_device_lost(lost_epoch);
                r.app.rt_mut().reset_shader_statuses();
            }
            loss.emit_diagnostic(key.as_deref());
        }
        for id in failed_ids {
            self.unmount_island(id);
        }
    }

    /// Schedules an uncapped redraw on any visible mounted sibling island whose surface-configure
    /// retry timer is due so `redraw_island` drains and reconfigures it without waiting for other events.
    pub(in crate::platform::web) fn wake_configure_retries(&mut self) {
        let now = crate::time::turn_now();
        let mut to_unmount = Vec::new();
        for slot in &self.slots {
            if let Some(r) = &mut *slot.running.borrow_mut()
                && r.draw.gpu().is_some_and(super::super::gpu::has_configure_retry_due)
            {
                let hidden = r.is_doc_hidden();
                if r.check_and_catch_up_raf_stall(hidden, &slot.window, now) {
                    to_unmount.push(slot.id);
                    continue;
                }
                if !web_math::raf_wake::web_canvas_wake_covered(r.raf_wake, hidden, r.suspended) {
                    r.frame_touch.mark_full();
                    r.request_redraw_uncapped(&slot.window);
                }
            }
        }
        for id in to_unmount {
            self.unmount_island(id);
        }
    }

    /// Processes `IslandHandle::unmount()`, `IslandHandle::request_redraw()`, and independent
    /// `AppHandle` updates/closes across all islands.
    pub(in crate::platform::web) fn process_controls(&mut self, proxy: &EventLoopProxy<Wake>) {
        let mut to_unmount = Vec::new();
        let mut newly_queued = Vec::new();
        for slot in &mut self.slots {
            if slot.control.unmount_requested()
                || slot.popup.as_ref().is_some_and(super::popup::PopupHost::is_closed)
            {
                to_unmount.push(slot.id);
                continue;
            }
            if let Some(popup) = &slot.popup {
                let close = {
                    let mut running = slot.running.borrow_mut();
                    popup.drain_handle_events(&slot.window, running.as_mut())
                };
                if close {
                    to_unmount.push(slot.id);
                    continue;
                }
            }
            if slot.independent_quit_unmounts && slot.shared.quitting.load(Ordering::Acquire) {
                to_unmount.push(slot.id);
                continue;
            }
            if slot.control.take_redraw_requested() {
                if let Some(r) = &mut *slot.running.borrow_mut() {
                    r.frame_touch.mark_full();
                    r.last_presented = None;
                    r.note_redraw_requested();
                }
                slot.window.request_redraw();
            }
            if slot.control.take_release_surface_buffers()
                && let Some(r) = &mut *slot.running.borrow_mut()
            {
                r.request_release_surface_buffers(&slot.window);
            }
            if let Some(r) = &mut *slot.running.borrow_mut() {
                let now = crate::time::turn_now();
                let hidden = r.is_doc_hidden();
                let mut pending_stall_catch_up = r.promote_raf_stall_if_due(hidden, now);
                if r.app.rt().text.families_behind() {
                    r.frame_touch.mark_full();
                    slot.window.request_redraw();
                } else if r.draw.gpu().is_some_and(super::super::gpu::has_configure_retry_due)
                    && !web_math::raf_wake::web_canvas_wake_covered(r.raf_wake, hidden, r.suspended)
                {
                    r.frame_touch.mark_full();
                    r.request_redraw_uncapped(&slot.window);
                }
                newly_queued.extend(r.app.take_queued_web_islands());
                if slot.independent_shared {
                    r.shortcuts.drain();
                    r.clipboard.receive_core(r.app.rt_mut());
                    r.frame_capture.receive_core(r.app.rt_mut());
                    if slot.shared.take_release_surface_buffers() {
                        r.request_release_surface_buffers(&slot.window);
                    }
                    let requests = slot.shared.take_window();
                    if let Some(scheme) = requests.color_scheme {
                        crate::window::set_app_color_scheme_state(scheme);
                    }
                    if let Some(after) = requests.quit {
                        if r.take_programmatic_quit(after) {
                            to_unmount.push(slot.id);
                            continue;
                        }
                    } else if matches!(requests.window, Some(crate::app::WindowRequest::Close)) {
                        to_unmount.push(slot.id);
                        continue;
                    }
                    if let Some(consent) = requests.quit_consent && r.apply_handle_quit_consent(consent) {
                        to_unmount.push(slot.id);
                        continue;
                    }
                    if requests.urgent {
                        r.frame_cap.arm_urgent();
                    }
                    let mut urgent_redraw = requests.urgent;
                    let stale_before = r.app.rt().stale();
                    let (had_app_updates, any_app_updated) = {
                        let _no_island = super::super::panic_hook::enter_no_island();
                        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Update);
                        let _receiving = r.shortcuts.receiving();
                        r.app.drain_updates_checked()
                    };
                    let is_alive = || !slot.control.is_closed();
                    let (had_island_updates, any_island_updated) = {
                        let _island = r.panic_target.enter();
                        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Update);
                        let _receiving = r.shortcuts.receiving();
                        r.app.drain_island_updates_checked(slot.id, &is_alive)
                    };
                    if slot.control.is_closed() {
                        to_unmount.push(slot.id);
                        continue;
                    }
                    let had_updates = had_app_updates || had_island_updates;
                    let any_updated = any_app_updated || any_island_updated;
                    if r.app.rt_mut().take_urgent_frame() {
                        r.frame_cap.arm_urgent();
                        urgent_redraw = true;
                    }
                    if had_updates || requests.woken || urgent_redraw {
                        let updates_changed = any_updated
                            || stale_before
                            || r.app.rt().stale()
                            || r.app.rt().needs_commit()
                            || r.app.rt().patch_pending()
                            || r.app.rt().has_pending_input()
                            || r.app.rt().has_pending_frame_captures()
                            || r.app.rt().has_pending_after_presented();
                        let host_changed = requests.color_scheme.is_some()
                            || requests.urgent
                            || r.app.rt().text.full_faces_behind()
                            || r.app.rt().text.families_behind()
                            || r.native_views.has_pending_focus_events();
                        let covered = web_math::raf_wake::web_canvas_wake_covered(
                            r.raf_wake,
                            r.is_doc_hidden(),
                            r.suspended,
                        );
                        let compositor_animating = r.app.compositor_animating();
                        let panic_target = &r.panic_target;
                        let outcome = r.app.apply_app_wake(
                            web_math::raf_wake::WebAppWakeInput {
                                is_app_wake: true,
                                covered,
                                host_changed,
                                had_updates,
                                updates_changed,
                                explicit_wake: requests.woken,
                                compositor_animating,
                            },
                            |poll| {
                                let _island = panic_target.enter();
                                let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Poll);
                                poll()
                            },
                        );
                        if outcome.urgent_frame {
                            r.frame_cap.arm_urgent();
                            urgent_redraw = true;
                        }
                        if outcome.mark_frame_full {
                            r.frame_touch.mark_full();
                        }
                        if outcome.needs_redraw {
                            if urgent_redraw {
                                r.request_redraw_uncapped(&slot.window);
                            } else {
                                r.request_redraw_capped(&slot.window, crate::time::Instant::now());
                            }
                        } else {
                            if matches!(outcome.plan, web_math::raf_wake::WebAppWakePlan::Redraw { .. }) && covered {
                                pending_stall_catch_up = false;
                                if outcome.covered_dirty {
                                    r.note_covered_dirty();
                                }
                                let _ = r.note_covered_trim_wake(crate::time::Instant::now());
                            }
                            r.commit_requests(&slot.window);
                            if had_island_updates {
                                r.sync_input(false);
                            }
                            if r.take_quit_or_consent() {
                                pending_stall_catch_up = false;
                                to_unmount.push(slot.id);
                            }
                        }
                    }
                } else {
                    let stale_before = r.app.rt().stale();
                    let is_alive = || !slot.control.is_closed();
                    let (had_updates, any_updated) = {
                        let _island = r.panic_target.enter();
                        let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Update);
                        let _receiving = r.shortcuts.receiving();
                        r.app.drain_island_updates_checked(slot.id, &is_alive)
                    };
                    if slot.control.is_closed() {
                        to_unmount.push(slot.id);
                        continue;
                    }
                    if had_updates {
                        let urgent_redraw = r.app.rt_mut().take_urgent_frame();
                        if urgent_redraw {
                            r.frame_cap.arm_urgent();
                        }
                        let updates_changed = any_updated
                            || stale_before
                            || r.app.rt().stale()
                            || r.app.rt().needs_commit()
                            || r.app.rt().patch_pending()
                            || r.app.rt().has_pending_input()
                            || r.app.rt().has_pending_frame_captures()
                            || r.app.rt().has_pending_after_presented();
                        let host_changed = urgent_redraw
                            || r.app.rt().text.full_faces_behind()
                            || r.app.rt().text.families_behind()
                            || r.native_views.has_pending_focus_events();
                        let covered = web_math::raf_wake::web_canvas_wake_covered(
                            r.raf_wake,
                            r.is_doc_hidden(),
                            r.suspended,
                        );
                        let compositor_animating = r.app.compositor_animating();
                        let panic_target = &r.panic_target;
                        let outcome = r.app.apply_app_wake(
                            web_math::raf_wake::WebAppWakeInput {
                                is_app_wake: true,
                                covered,
                                host_changed,
                                had_updates: true,
                                updates_changed,
                                explicit_wake: false,
                                compositor_animating,
                            },
                            |poll| {
                                let _island = panic_target.enter();
                                let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Poll);
                                poll()
                            },
                        );
                        if outcome.mark_frame_full {
                            r.frame_touch.mark_full();
                        }
                        if outcome.needs_redraw {
                            if urgent_redraw {
                                r.request_redraw_uncapped(&slot.window);
                            } else {
                                r.request_redraw_capped(&slot.window, crate::time::Instant::now());
                            }
                        } else {
                            if matches!(outcome.plan, web_math::raf_wake::WebAppWakePlan::Redraw { .. }) && covered {
                                pending_stall_catch_up = false;
                                if outcome.covered_dirty {
                                    r.note_covered_dirty();
                                }
                                let _ = r.note_covered_trim_wake(crate::time::Instant::now());
                            }
                            r.commit_requests(&slot.window);
                            r.sync_input(false);
                            if r.take_quit_or_consent() {
                                pending_stall_catch_up = false;
                                to_unmount.push(slot.id);
                            }
                        }
                    }
                }
                if pending_stall_catch_up && r.run_stalled_catch_up_wake(&slot.window, now) {
                    to_unmount.push(slot.id);
                }
            }
        }
        for id in to_unmount {
            self.unmount_island(id);
        }
        if !newly_queued.is_empty() {
            for sub in newly_queued {
                let is_popup = sub.popup.is_some();
                if let Err(err) = self.enqueue(sub) && !is_popup {
                    error(&err, None, true, false);
                }
            }
            proxy.send_event(Wake::Islands).ok();
        }
    }

    /// Marks every island belonging to shared-state `group_id` dirty and schedules its redraw.
    pub(in crate::platform::web) fn sync_shared_group(&mut self, group_id: u64) {
        let mut to_unmount = Vec::new();
        for slot in &mut self.slots {
            if let Some(r) = &mut *slot.running.borrow_mut()
                && r.app.state_group() == Some(group_id)
            {
                let _island = r.panic_target.enter();
                if r.app.sync_shared_state() {
                    let (hidden, now) = (r.is_doc_hidden(), crate::time::turn_now());
                    r.frame_touch.mark_full();
                    let _ = r.promote_raf_stall_if_due(hidden, now);
                    if web_math::raf_wake::web_canvas_wake_covered(r.raf_wake, hidden, r.suspended) {
                        if r.app.covered_wake() || r.app.rt().needs_commit() {
                            r.note_covered_dirty();
                        }
                        let _ = r.note_covered_trim_wake(now);
                        r.commit_requests(&slot.window);
                        if r.take_quit_or_consent() {
                            to_unmount.push(slot.id);
                        }
                    } else {
                        r.request_redraw(&slot.window);
                    }
                }
            }
        }
        for id in to_unmount {
            self.unmount_island(id);
        }
    }

    /// Promotes every mounted island whose armed rAF crossed `WEB_RAF_STALL` and runs its
    /// immediate catch-up `covered_wake`.
    pub(in crate::platform::web) fn check_raf_stalls(&mut self, now: crate::time::Instant) {
        let mut to_unmount = Vec::new();
        for slot in &self.slots {
            let quitting = slot.control.unmount_requested()
                || (slot.independent_quit_unmounts && slot.shared.quitting.load(Ordering::Acquire));
            if quitting {
                continue;
            }
            if let Ok(mut running) = slot.running.try_borrow_mut()
                && let Some(r) = &mut *running
                && r.check_and_catch_up_raf_stall(r.is_doc_hidden(), &slot.window, now)
            {
                to_unmount.push(slot.id);
            }
        }
        for id in to_unmount {
            self.unmount_island(id);
        }
    }

    /// Earliest remaining stall wait across mounted active, visible, non-suspended `Armed` islands.
    pub(in crate::platform::web) fn earliest_raf_stall_remaining(
        &self,
        now: crate::time::Instant,
    ) -> Option<std::time::Duration> {
        web_math::raf_wake::web_raf_watchdog_delay(self.slots.iter().map(|slot| {
            let quitting = slot.control.unmount_requested()
                || (slot.independent_quit_unmounts && slot.shared.quitting.load(Ordering::Acquire));
            let rem = slot.running.try_borrow().ok().and_then(|running| {
                let r = running.as_ref()?;
                web_math::raf_wake::web_raf_stall_remaining(
                    r.raf_wake,
                    r.is_doc_hidden(),
                    r.suspended,
                    now,
                )
            });
            (quitting, rem)
        }))
    }
}
