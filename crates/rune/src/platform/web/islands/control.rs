use std::sync::atomic::Ordering;

use winit::event_loop::EventLoopProxy;

use super::super::{Wake, error, web_math};
use super::IslandManager;

impl IslandManager {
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
                }
                slot.window.request_redraw();
            }
            if let Some(r) = &mut *slot.running.borrow_mut() {
                newly_queued.extend(r.app.take_queued_web_islands());
                if slot.independent_shared {
                    r.shortcuts.drain();
                    r.clipboard.receive_core(r.app.rt_mut());
                    r.frame_capture.receive_core(r.app.rt_mut());
                    let requests = slot.shared.take_window();
                    if let Some(scheme) = requests.color_scheme {
                        crate::window::set_app_color_scheme_state(scheme);
                    }
                    if requests.quit.is_some() || matches!(requests.window, Some(crate::app::WindowRequest::Close)) {
                        to_unmount.push(slot.id);
                        continue;
                    }
                    let had_updates = {
                        let _receiving = r.shortcuts.receiving();
                        r.app.drain_updates()
                    };
                    if had_updates || requests.woken {
                        r.frame_touch.mark_full();
                        if !had_updates {
                            r.app.rt_mut().invalidate();
                        }
                        if web_math::web_wake_covered(!slot.shared.is_visible(), r.suspended) {
                            r.app.covered_wake();
                            r.commit_requests(&slot.window);
                            if r.app.rt_mut().shell_request.take().is_some() {
                                to_unmount.push(slot.id);
                            }
                        } else {
                            slot.window.request_redraw();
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
                && r.app.sync_shared_state()
            {
                r.frame_touch.mark_full();
                if web_math::web_wake_covered(!slot.shared.is_visible(), r.suspended) {
                    r.app.covered_wake();
                    r.commit_requests(&slot.window);
                } else {
                    slot.window.request_redraw();
                }
            }
        }
    }
}
