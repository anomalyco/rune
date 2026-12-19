//! File drags: the native and winit steps a window hands the runtime, in order.

use super::*;

impl Host {
    /// Hands the runtime the file drag winit reported since the last pass, in order: the files
    /// that entered, as one drag, and those dropped, as one drop, each at a fresh pointer
    /// sample; and, while the drag is over the window, a new sample, which redraws only when it
    /// changes the drop target. Runs even while the window is covered, as queued input does.
    #[doc(hidden)] pub fn flush_files(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        crate::overlay::runtime_hooks::shell_presenters::drag_out_pump_x11();
        if self.poll_gpu_loss() { self.files = FileDrop::default(); return; }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland
            && (crate::app_drag::is_globally_active()
                || self.win.as_ref().is_some_and(|l| l.native.drop_target.is_some()))
        {
            self.sync_wayland_drop();
        }
        #[cfg(target_os = "macos")]
        let native = self.win.as_ref().map(|l| crate::platform::macos::drop::take(&l.window)).unwrap_or_default();
        #[cfg(target_os = "windows")]
        let native = self.win.as_ref().map(|l| crate::platform::win32::drop_target::take(&l.window)).unwrap_or_default();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let (native, app_drag_steps, wayland_drop_lost) = match self.win.as_ref().filter(|l| l.native.drop_target.is_some() || l.native.clipboard_hold.is_some()) {
            Some(l) => {
                let (steps, lost) = crate::platform::wayland::drop::take(&l.window);
                let app_steps = if self.wayland && l.native.drop_target.is_some() {
                    crate::platform::wayland::drop::take_app_drag(&l.window)
                } else {
                    Vec::new()
                };
                (steps, app_steps, lost)
            }
            None => (Vec::new(), Vec::new(), false),
        };
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if wayland_drop_lost {
            self.wayland_drop_display_lost();
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let app_drag_queued = self.flush_wayland_app_drag(app_drag_steps);
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let app_drag_queued = false;
        #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
        let native: Vec<FileStep> = Vec::new();
        let Some(l) = self.win.as_ref().filter(|_| self.life.shown()) else {
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if let Some(l) = self.win.as_ref() {
                if l.native.drop_target.is_some() {
                    crate::platform::wayland::drop::set_feedback(
                        &l.window,
                        Some(&crate::DropFeedback::none()),
                    );
                }
                #[cfg(feature = "x11")]
                if l.native.x11_drag_window.is_some() {
                    use winit::platform::x11::WindowExtX11;
                    l.native.x11_dnd_gen.set(0);
                    l.window.set_x11_dnd_feedback(false);
                }
            }
            self.files = FileDrop::default();
            return;
        };
        let f = &mut self.files;
        let rt = self.app.rt_mut();
        let zoom = rt.zoom();
        // Native drop targets (AppKit, Win32 OLE, Wayland) report each step in window points;
        // winit's fallback events omit the position, so the host samples the pointer for them.
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let native = {
            let live_mods = crate::window::map_mods(self.mods);
            let mut steps = native;
            if live_mods != crate::Mods::default() {
                for step in &mut steps {
                    match step {
                        FileStep::EnterWith { mods, .. }
                        | FileStep::EnterTextWith { mods, .. }
                        | FileStep::EnterFilesAndTextWith { mods, .. }
                        | FileStep::MoveWith { mods, .. }
                        | FileStep::DropWith { mods, .. }
                        | FileStep::DropTextWith { mods, .. }
                        | FileStep::DropFilesAndTextWith { mods, .. }
                            if *mods == crate::Mods::default() => { *mods = live_mods; }
                        _ => {}
                    }
                }
            }
            steps
        };
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let wayland_has_move = native.iter().any(|s| matches!(s, FileStep::EnterWith { .. } | FileStep::MoveWith { .. }));
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        let x11_gen = if l.native.x11_drag_window.is_some() {
            winit::platform::x11::WindowExtX11::x11_dnd_feedback_gen(l.window.as_ref())
        } else {
            0
        };
        let steps: Vec<_> = native.into_iter().chain(std::mem::take(&mut f.steps)).collect();
        let mut queued = f.dispatch_steps(
            rt,
            steps,
            |f| {
                let pointer = crate::input::drop_pointer::DropPointer::new();
                f.at = pointer.sample(&l.window, zoom);
                f.pointer = Some(pointer);
                f.at
            },
            |f| {
                // A drop with no drag before it (Windows' WM_DROPFILES) samples too.
                let pointer = f.pointer.take().unwrap_or_else(crate::input::drop_pointer::DropPointer::new);
                pointer.sample(&l.window, zoom).or(f.at.take())
            },
        );
        // Sampled even when still, which also notices a target that unmounted under the drag.
        if !queued && let Some(at) = f.pointer.as_ref().and_then(|p| p.sample(&l.window, zoom)) {
            f.at = Some(at);
            let now = crate::time::now();
            let _input = crate::input::time::scope(Some(now));
            queued = rt.drag_files_to(Some(at));
            if queued { crate::input::time::record_last(now); }
        }
        let queued = queued || app_drag_queued;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let needs_promised_redraw = {
            let wl = self.wayland
                && wayland_has_move
                && l.native.drop_target.is_some()
                && crate::platform::wayland::drop::has_pending_promised_feedback(&l.window);
            #[cfg(feature = "x11")]
            let x11 = l.native.x11_drag_window.is_some()
                && l.native.x11_dnd_gen.replace(x11_gen) != x11_gen
                && rt.dragging_files();
            #[cfg(not(feature = "x11"))]
            let x11 = false;
            wl || x11
        };
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let needs_promised_redraw = false;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if !queued && !needs_promised_redraw && self.wayland && rt.has_app_drag_pending() {
            l.request_redraw();
            return;
        }
        if !queued && !needs_promised_redraw { return; }
        let covered = self.life.covered() || l.minimized();
        let _ = l;
        self.note_input_now();
        if !covered {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        } else {
            self.covered_frame();
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if self.wayland && crate::app_drag::has_pending_ends() {
                self.native_handle.send(|_| crate::window::WakeEvent::FileDrop);
            }
            self.shell(event_loop);
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn flush_wayland_app_drag(
        &mut self,
        steps: Vec<crate::platform::wayland::drop::AppDragStep>,
    ) -> bool {
        use crate::platform::wayland::drop::AppDragStep;
        if !self.wayland {
            return false;
        }
        let mut queued = false;
        if !steps.is_empty() {
            let zoom = self.app.rt().zoom();
            let click_through =
                self.native_handle.native.click_through.load(std::sync::atomic::Ordering::Acquire);
            let concealed =
                self.native_handle.native.concealed.load(std::sync::atomic::Ordering::Acquire);
            let visible = crate::window::app_drag::drag_target_visible(
                self.life.shown(),
                self.win.as_ref().is_none_or(Win::is_minimized_native),
                click_through,
                concealed,
            );
            let _input = crate::input::time::arrived_now();
            for step in steps {
                match step {
                    AppDragStep::Hover { drag_id, at }
                        if crate::app_drag::is_global_id(drag_id) && visible =>
                    {
                        self.app.pointer_move(at.0 / zoom, at.1 / zoom);
                        queued = true;
                    }
                    AppDragStep::Leave { drag_id } if crate::app_drag::is_global_id(drag_id) => {
                        self.app.rt_mut().pointer_leave();
                        queued = true;
                    }
                    AppDragStep::Drop { drag_id, at } if crate::app_drag::is_global_id(drag_id) => {
                        if visible {
                            self.app.pointer_up(at.0 / zoom, at.1 / zoom);
                            queued = true;
                        } else if let Some(active) = crate::app_drag::take_global_if_id(drag_id) {
                            crate::app_drag::push_pending_end(
                                active.source_window,
                                drag_id,
                                rune_el::app_drag::PayloadDragOutcome::Cancelled,
                            );
                            self.native_handle.send(|_| crate::window::WakeEvent::FileDrop);
                        }
                    }
                    AppDragStep::End { drag_id, outside }
                        if crate::app_drag::is_global_id(drag_id) =>
                    {
                        self.control_click = false;
                        if self.app.rt_mut().finish_covered_app_drag_release(outside, None) {
                            queued = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        let active_id = crate::app_drag::global_id();
        let owns_active = self.app.rt().owns_active_app_drag();
        if let Some(l) = self.win.as_ref().filter(|l| l.native.drop_target.is_some()) {
            crate::platform::wayland::drop::sync_app_drag(&l.window, active_id);
            if self.life.shown() && owns_active && let Some(drag_id) = active_id {
                crate::platform::wayland::serial::wire::drain_window(&l.window);
                crate::platform::wayland::drop::begin_app_drag(&l.window, drag_id);
            }
        }
        queued
    }

    #[doc(hidden)] pub fn on_hovered_file(&mut self, path: std::path::PathBuf) { self.files.file(path, false); }

    #[doc(hidden)] pub fn on_dropped_file(&mut self, path: std::path::PathBuf) { self.files.file(path, true); }

    #[doc(hidden)] pub fn on_hovered_file_cancelled(&mut self) { self.files.steps.push(FileStep::Leave); }
}