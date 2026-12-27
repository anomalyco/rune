//! A file drag from another app: what the host gathers between passes.

use std::path::PathBuf;
use std::time::Duration;

use rune_transfer::drag_out::{DragOperation, DragOperations};

/// A file drag from another app over the window. winit reports one event per file; the host
/// gathers them and hands the runtime one drag and one drop (`Host::flush_files`).
#[derive(Default)]
#[doc(hidden)] pub struct FileDrop {
    /// What winit reported since the last pass, in order.
    #[doc(hidden)] pub steps: Vec<FileStep>,
    /// Samples the pointer while the drag is over the window, and where it last was.
    #[doc(hidden)] pub pointer: Option<crate::input::drop_pointer::DropPointer>,
    #[doc(hidden)] pub at: Option<(f32, f32)>,
    /// Latest X11 XDND position generation dispatched into the runtime by `OverlayCore`.
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub x11_dnd_gen: u64,
}

/// One step of a file drag over a window. Native drop targets (AppKit, Win32 OLE, Wayland
/// `wl_data_device`) supply the pointer's place in window points (`Some(at)`); winit's fallback
/// events (`HoveredFile`, `DroppedFile`) omit it (`None`), so the host samples the pointer.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub enum FileStep {
    Enter(Vec<PathBuf>, Option<(f32, f32)>),
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    EnterWith {
        paths: Vec<PathBuf>,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    },
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
    Move((f32, f32)),
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    MoveWith {
        at: (f32, f32),
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    },
    Drop(Vec<PathBuf>, Option<(f32, f32)>),
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    EnterTextWith {
        at: (f32, f32),
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    EnterFilesAndTextWith {
        paths: Vec<PathBuf>,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    },
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    DropWith {
        paths: Vec<PathBuf>,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    },
    #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    DropTextWith {
        text: String,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    DropFilesAndTextWith {
        paths: Vec<PathBuf>,
        text: String,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    },
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    EnterOfferWith {
        mimes: Vec<String>,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    },
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    DropOfferWith {
        mimes: Vec<String>,
        at: (f32, f32),
        mods: crate::Mods,
        allowed: DragOperations,
        operation: Option<DragOperation>,
    },
    #[cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    DropReadResult {
        read_id: u64,
        result: Result<Vec<u8>, crate::el::DropReadError>,
    },
    Leave,
}

impl FileDrop {
    /// One file of a drag that entered (`drop` false) or dropped: the run of files it belongs
    /// to grows, or a new run starts.
    #[doc(hidden)] pub fn file(&mut self, path: PathBuf, drop: bool) {
        match self.steps.last_mut() {
            Some(FileStep::Enter(files, None)) if !drop => files.push(path),
            Some(FileStep::Drop(files, None)) if drop => files.push(path),
            _ => self.steps.push(if drop { FileStep::Drop(vec![path], None) } else { FileStep::Enter(vec![path], None) }),
        }
    }

    /// Feeds gathered live file drag/drop steps into `rt` inside a live arrival-time scope so
    /// drop handlers see `Tx::input_time()` and `last_input()` updates. Returns whether any step
    /// queued work for the next frame.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn dispatch_steps(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        steps: Vec<FileStep>,
        mut enter_at: impl FnMut(&mut Self) -> Option<(f32, f32)>,
        mut drop_at: impl FnMut(&mut Self) -> Option<(f32, f32)>,
    ) -> bool {
        if steps.is_empty() { return false; }
        let _input = crate::input::time::arrived_now();
        let zoom = rt.zoom();
        let view_at = |(x, y): (f32, f32)| (x / zoom, y / zoom);
        let mut queued = false;
        for step in steps {
            queued |= match step {
                FileStep::Enter(paths, Some(p)) => { rt.drag_files(paths, Some(view_at(p))); true }
                FileStep::Enter(paths, None) => {
                    let at = enter_at(self).or_else(|| rt.pointer());
                    rt.drag_files(paths, at);
                    true
                }
                FileStep::EnterWith { paths, at, mods, allowed, operation } => {
                    rt.drag_files_with_selected(paths, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::Move(p) => rt.drag_files_to(Some(view_at(p))),
                FileStep::MoveWith { at, mods, allowed, operation } => {
                    rt.drag_files_to_with_selected(Some(view_at(at)), mods, allowed, operation)
                }
                FileStep::Drop(paths, Some(p)) => {
                    crate::marks::first_input("drop");
                    rt.drop_files(paths, Some(view_at(p)));
                    true
                }
                FileStep::Drop(paths, None) => {
                    crate::marks::first_input("drop");
                    let at = drop_at(self).or_else(|| rt.pointer());
                    rt.drop_files(paths, at);
                    true
                }
                FileStep::EnterTextWith { at, mods, allowed, operation } => {
                    rt.drag_text_with_selected(Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::EnterFilesAndTextWith { paths, at, mods, allowed, operation } => {
                    rt.drag_files_and_text_with_selected(paths, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::DropWith { paths, at, mods, allowed, operation } => {
                    crate::marks::first_input("drop");
                    rt.drop_files_with(paths, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::DropTextWith { text, at, mods, allowed, operation } => {
                    crate::marks::first_input("drop");
                    rt.drop_text_with(text, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::DropFilesAndTextWith { paths, text, at, mods, allowed, operation } => {
                    crate::marks::first_input("drop");
                    rt.drop_files_and_text_with(paths, text, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::EnterOfferWith { mimes, at, mods, allowed, operation } => {
                    rt.drag_offer_with_selected(mimes, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::DropOfferWith { mimes, at, mods, allowed, operation } => {
                    crate::marks::first_input("drop");
                    rt.drop_offer_with(mimes, Some(view_at(at)), mods, allowed, operation);
                    true
                }
                FileStep::DropReadResult { read_id, result } => {
                    rt.complete_drop_read(read_id, result)
                }
                FileStep::Leave => {
                    self.pointer = None;
                    self.at = None;
                    rt.drag_files_leave();
                    true
                }
            };
        }
        queued
    }
}

/// How often a file drag's position is sampled while it's over the window.
#[doc(hidden)] pub const DROP_SAMPLE: Duration = Duration::from_millis(16);
