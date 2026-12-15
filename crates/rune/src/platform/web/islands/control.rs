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
        for slot in &self.slots {
            if let Some(r) = &mut *slot.running.borrow_mut()
                && r.draw.gpu().is_some_and(super::super::gpu::has_configure_retry_due)
                && !web_math::raf_wake::web_canvas_wake_covered(
                    r.raf_wake,
                    !slot.shared.is_visible(),
                    r.suspended,
                )
            {
                r.frame_touch.mark_full();
                r.request_redraw_uncapped(&slot.window);
            }
        }
    }

    /// Processes `IslandHandle::unmount()`, `IslandHandle::request_redraw()`, and independent
    /// `AppHandle` updates/closes across all islands.
    pub(in crate::platform::web) fn process_controls(&mut self, proxy: &EventLoopProxy<Wake>) {
        let mut to_unmount = Vec::new();
        let mut newly_queued = Vec::new();
        for slot in &mut self.slots {
            if slot.control.unmount_requested() {
                to_unmount.push(slot.id);
                continue;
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
            if let Some(r) = &mut *slot.running.borrow_mut() {
                if r.app.rt().text.families_behind() {
                    r.frame_touch.mark_full();
                    slot.window.request_redraw();
                } else if r.draw.gpu().is_some_and(super::super::gpu::has_configure_retry_due)
                    && !web_math::raf_wake::web_canvas_wake_covered(
                        r.raf_wake,
                        !slot.shared.is_visible(),
                        r.suspended,
                    )
                {
                    r.frame_touch.mark_full();
                    r.request_redraw_uncapped(&slot.window);
                }
                newly_queued.extend(r.app.take_queued_web_islands());
                if slot.independent_shared {
                    r.shortcuts.drain();
                    r.clipboard.receive_core(r.app.rt_mut());
                    r.frame_capture.receive_core(r.app.rt_mut());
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
                            !slot.shared.is_visible(),
                            r.suspended,
                        );
                        let plan = web_math::raf_wake::plan_web_app_wake(web_math::raf_wake::WebAppWakeInput {
                            is_app_wake: true,
                            covered,
                            host_changed,
                            had_updates,
                            updates_changed,
                            explicit_wake: requests.woken,
                            compositor_animating: r.app.compositor_animating(),
                        });
                        let mut needs_redraw = false;
                        if !matches!(plan, web_math::raf_wake::WebAppWakePlan::QuietNoOp) {
                            r.app.rt_mut().cancel_timer_frame();
                        }
                        match plan {
                            web_math::raf_wake::WebAppWakePlan::QuietNoOp => {
                                r.commit_requests(&slot.window);
                                if had_island_updates {
                                    r.sync_input(false);
                                }
                                if r.take_quit_or_consent() {
                                    to_unmount.push(slot.id);
                                }
                                r.app.rt_mut().schedule_pending_wakes();
                            }
                            web_math::raf_wake::WebAppWakePlan::TryQuietAppPoll => {
                                let _island = r.panic_target.enter();
                                let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Poll);
                                match r.app.app_wake() {
                                    Some(false) => {
                                        r.commit_requests(&slot.window);
                                        if had_island_updates {
                                            r.sync_input(false);
                                        }
                                        if r.take_quit_or_consent() {
                                            to_unmount.push(slot.id);
                                        }
                                    }
                                    Some(true) | None => {
                                        if r.app.rt_mut().take_urgent_frame() {
                                            r.frame_cap.arm_urgent();
                                            urgent_redraw = true;
                                        }
                                        r.frame_touch.mark_full();
                                        needs_redraw = true;
                                    }
                                }
                            }
                            web_math::raf_wake::WebAppWakePlan::Redraw { invalidate } => {
                                r.frame_touch.mark_full();
                                if invalidate {
                                    r.app.rt_mut().invalidate();
                                }
                                if covered {
                                    if r.app.covered_wake() || r.app.rt().needs_commit() {
                                        r.note_covered_dirty();
                                    }
                                    let _ = r.note_covered_trim_wake(crate::time::Instant::now());
                                    r.commit_requests(&slot.window);
                                    if had_island_updates {
                                        r.sync_input(false);
                                    }
                                    if r.take_quit_or_consent() {
                                        to_unmount.push(slot.id);
                                    }
                                } else {
                                    needs_redraw = true;
                                }
                            }
                        }
                        if needs_redraw {
                            if urgent_redraw {
                                r.request_redraw_uncapped(&slot.window);
                            } else {
                                r.request_redraw_capped(&slot.window, crate::time::Instant::now());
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
                            !slot.shared.is_visible(),
                            r.suspended,
                        );
                        let plan = web_math::raf_wake::plan_web_app_wake(web_math::raf_wake::WebAppWakeInput {
                            is_app_wake: true,
                            covered,
                            host_changed,
                            had_updates: true,
                            updates_changed,
                            explicit_wake: false,
                            compositor_animating: r.app.compositor_animating(),
                        });
                        match plan {
                            web_math::raf_wake::WebAppWakePlan::QuietNoOp
                            | web_math::raf_wake::WebAppWakePlan::TryQuietAppPoll => {
                                r.commit_requests(&slot.window);
                                r.sync_input(false);
                                if r.take_quit_or_consent() {
                                    to_unmount.push(slot.id);
                                }
                                r.app.rt_mut().schedule_pending_wakes();
                            }
                            web_math::raf_wake::WebAppWakePlan::Redraw { invalidate } => {
                                r.app.rt_mut().cancel_timer_frame();
                                r.frame_touch.mark_full();
                                if invalidate {
                                    r.app.rt_mut().invalidate();
                                }
                                if covered {
                                    if r.app.covered_wake() || r.app.rt().needs_commit() {
                                        r.note_covered_dirty();
                                    }
                                    let _ = r.note_covered_trim_wake(crate::time::Instant::now());
                                    r.commit_requests(&slot.window);
                                    r.sync_input(false);
                                    if r.take_quit_or_consent() {
                                        to_unmount.push(slot.id);
                                    }
                                } else if urgent_redraw {
                                    r.request_redraw_uncapped(&slot.window);
                                } else {
                                    r.request_redraw_capped(&slot.window, crate::time::Instant::now());
                                }
                            }
                        }
                    }
                }
            }
        }
        for id in to_unmount {
            self.unmount_island(id);
        }
        if !newly_queued.is_empty() {
            for sub in newly_queued {
                if let Err(err) = self.enqueue(sub) {
                    error(&err, None, true, false);
                }
            }
            proxy.send_event(Wake::Islands).ok();
        }
    }

    /// Marks every island belonging to shared-state `group_id` dirty and schedules its redraw.
    pub(in crate::platform::web) fn sync_shared_group(&mut self, group_id: u64) {
        for slot in &mut self.slots {
            if let Some(r) = &mut *slot.running.borrow_mut()
                && r.app.state_group() == Some(group_id)
            {
                let _island = r.panic_target.enter();
                if r.app.sync_shared_state() {
                r.frame_touch.mark_full();
                if web_math::raf_wake::web_canvas_wake_covered(
                    r.raf_wake,
                    !slot.shared.is_visible(),
                    r.suspended,
                ) {
                    if r.app.covered_wake() || r.app.rt().needs_commit() {
                        r.note_covered_dirty();
                    }
                    let _ = r.note_covered_trim_wake(crate::time::Instant::now());
                    r.commit_requests(&slot.window);
                } else {
                    r.request_redraw(&slot.window);
                }
                }
            }
        }
    }
}
