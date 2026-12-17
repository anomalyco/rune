//! System drag-and-drop bridge helpers on [`BoxedApp`].

use std::path::PathBuf;

use rune_transfer::drag_out::{DragOperation, DragOperations, DragOutStart, DragOutcome};

use crate::Mods;
use crate::platform::ios::drag_drop::DropSessionKind;

use super::BoxedApp;

impl BoxedApp {
    pub(super) fn has_drop_targets_impl(&self) -> bool {
        self.state
            .core()
            .is_some_and(|core| core.has_drop_targets())
    }

    pub(super) fn drop_hover_enter_impl(
        &mut self,
        kind: &DropSessionKind,
        at: (f32, f32),
        allowed: DragOperations,
    ) -> Option<DragOperation> {
        let mapped = self.state.map_window_point(at.0, at.1);
        let rt = self.state.core_mut()?;
        let _input = crate::input::time::arrived_now();
        match kind {
            DropSessionKind::Unsupported => return None,
            DropSessionKind::Files(paths) => {
                rt.drag_files_with(paths.clone(), mapped, Mods::default(), allowed);
            }
            DropSessionKind::Text => {
                rt.drag_text_with(mapped, Mods::default(), allowed);
            }
            DropSessionKind::FilesAndText(paths) => {
                rt.drag_files_and_text_with_selected(
                    paths.clone(),
                    mapped,
                    Mods::default(),
                    allowed,
                    None,
                );
            }
        }
        self.state.evaluate_drop_operation()
    }

    pub(super) fn drop_hover_move_impl(
        &mut self,
        at: (f32, f32),
        allowed: DragOperations,
    ) -> (bool, Option<DragOperation>) {
        if self.host.is_none() {
            return (false, None);
        }
        let mapped = self.state.map_window_point(at.0, at.1);
        let Some(rt) = self.state.core_mut() else {
            return (false, None);
        };
        let _input = crate::input::time::arrived_now();
        let queued = rt.drag_files_to_with(mapped, Mods::default(), allowed);
        (queued, self.state.evaluate_drop_operation())
    }

    pub(super) fn drop_hover_leave_impl(&mut self) {
        if let Some(rt) = self.state.core_mut() {
            let _input = crate::input::time::arrived_now();
            rt.drag_files_leave();
        }
    }

    pub(super) fn deliver_drop_impl(
        &mut self,
        paths: Vec<PathBuf>,
        text: Option<String>,
        at: (f32, f32),
        allowed: DragOperations,
        operation: Option<DragOperation>,
    ) {
        if self.host.is_none() {
            return;
        }
        let mapped = self.state.map_window_point(at.0, at.1);
        let Some(rt) = self.state.core_mut() else {
            return;
        };
        let _input = crate::input::time::arrived_now();
        match (paths.is_empty(), text) {
            (false, Some(text)) => {
                crate::marks::first_input("drop");
                rt.drop_files_and_text_with(
                    paths,
                    text,
                    mapped,
                    Mods::default(),
                    allowed,
                    operation,
                );
            }
            (false, None) => {
                crate::marks::first_input("drop");
                rt.drop_files_with(paths, mapped, Mods::default(), allowed, operation);
            }
            (true, Some(text)) => {
                crate::marks::first_input("drop");
                rt.drop_text_with(text, mapped, Mods::default(), allowed, operation);
            }
            (true, None) => {
                rt.drag_files_leave();
            }
        }
    }

    pub(super) fn begin_drag_out_at_impl(&mut self, x: f32, y: f32) -> Option<DragOutStart> {
        if self.host.is_none() {
            return None;
        }
        let _input = crate::input::time::arrived_now();
        self.state.begin_drag_out_at_window(x, y)
    }

    pub(super) fn finish_drag_out_impl(&mut self, path: String, outcome: DragOutcome) {
        if let Some(rt) = self.state.core_mut() {
            rt.finish_drag_out(path, outcome);
        }
    }
}
