//! File drags: the native and winit steps a window hands the runtime, in order.

use super::*;

impl Host {
    /// Hands the runtime the file drag winit reported since the last pass, in order: the files
    /// that entered, as one drag, and those dropped, as one drop, each at a fresh pointer
    /// sample; and, while the drag is over the window, a new sample, which redraws only when it
    /// changes the drop target. Runs even while the window is covered, as queued input does.
    pub(in crate::window) fn flush_files(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(x11)]
        crate::platform::x11::drag_source::pump();
        if self.poll_gpu_loss() { self.files = FileDrop::default(); return; }
        #[cfg(target_os = "macos")]
        let native = self.win.as_ref().map(|l| crate::platform::macos::drop::take(&l.window)).unwrap_or_default();
        #[cfg(target_os = "windows")]
        let native = self.win.as_ref().map(|l| crate::platform::win32::drop_target::take(&l.window)).unwrap_or_default();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let (native, wayland_drop_lost) = match self.win.as_ref().filter(|l| l.native.drop_target.is_some() || l.native.clipboard_hold.is_some()) {
            Some(l) => crate::platform::wayland::drop::take(&l.window),
            None => (Vec::new(), false),
        };
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if wayland_drop_lost {
            self.wayland_drop_display_lost();
        }
        #[cfg(not(any(target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
        let native: Vec<FileStep> = Vec::new();
        let Some(l) = self.win.as_ref().filter(|_| self.life.shown()) else {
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
        if !queued { return; }
        let covered = self.life.covered() || l.minimized();
        let _ = l;
        self.note_input(crate::time::now());
        if !covered {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        } else {
            self.covered_frame();
            self.shell(event_loop);
        }
    }

    pub(super) fn on_hovered_file(&mut self, path: std::path::PathBuf) { self.files.file(path, false); }

    pub(super) fn on_dropped_file(&mut self, path: std::path::PathBuf) { self.files.file(path, true); }

    pub(super) fn on_hovered_file_cancelled(&mut self) { self.files.steps.push(FileStep::Leave); }
}
