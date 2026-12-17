//! Browser canvas drag-and-drop bridge for cross-target `El::on_drop_file_handles` targets.
//!
//! Browsers hide dropped filenames until `drop`, so `file_drag_over` feeds an opaque handle drag
//! into `RuntimeCore` to drive `on_drop_hover` / `on_drop_move` / `drop_feedback` and synchronously
//! report `dropEffect` back to `bridge.js`. `file_drop` claims browser `File` handles as
//! `FileHandle` values, filters them by filename/extension through hit-tested drop targets, and
//! reports whether a Rune drop target claimed the drop so `bridge.js` falls back to focused
//! text-field paste only when no drop target claimed it.

use crate::platform::web::app::WebAppExt as _;
use std::sync::Arc;
use wasm_bindgen::{JsValue, prelude::*};
use rune_window::window::Window;

use crate::drag_out::{DragOperation, DragOperations};
use crate::file_dialog::FileHandle;
use super::Running;

#[wasm_bindgen(module = "/src/platform/web/bridge.js")]
extern "C" {
    #[wasm_bindgen(js_name = syncDrop)]
    fn sync_drop(handle: &JsValue, effect: &str);
    #[wasm_bindgen(js_name = syncDropClaimed)]
    fn sync_drop_claimed(handle: &JsValue, claimed: bool);
}

fn parse_effect_allowed(raw: Option<&str>) -> DragOperations {
    match raw.unwrap_or("all") {
        "none" => DragOperations::default(),
        "copy" => DragOperations::COPY,
        "move" => DragOperations::MOVE,
        "link" => DragOperations::LINK,
        "copyMove" => DragOperations::COPY | DragOperations::MOVE,
        "copyLink" => DragOperations::COPY | DragOperations::LINK,
        "linkMove" => DragOperations::LINK | DragOperations::MOVE,
        _ => DragOperations::ALL,
    }
}

fn format_drop_effect(op: Option<DragOperation>) -> &'static str {
    match op {
        Some(DragOperation::Copy) => "copy",
        Some(DragOperation::Move) => "move",
        Some(DragOperation::Link) => "link",
        Some(DragOperation::Ask) => "copy",
        Some(_) => "copy",
        None => "none",
    }
}

fn drag_point(rt: &crate::runtime::RuntimeCore, event: &rune_json::Value) -> Option<(f32, f32)> {
    let (x, y) = event["x"].as_f64().zip(event["y"].as_f64())?;
    let (vx, vy) = crate::input::host_events::window_point(rt, x as f32, y as f32);
    Some((vx, vy + rt.page_window().0))
}

fn drag_mods(event: &rune_json::Value) -> crate::Mods {
    crate::input::key_table::web_mods(
        event["shift"].as_bool().unwrap_or(false),
        event["ctrl"].as_bool().unwrap_or(false),
        event["alt"].as_bool().unwrap_or(false),
        event["meta"].as_bool().unwrap_or(false),
    )
}

fn claim_drop_handles(files: &rune_json::Value) -> Vec<FileHandle> {
    let Some(files) = files.as_array() else { return Vec::new() };
    files
        .iter()
        .filter_map(|f| {
            let file_id = u32::try_from(f["id"].as_u64()?).ok()?;
            if !crate::file_dialog::claim_web_picked_file(file_id) {
                return None;
            }
            let name = f["name"].as_str().unwrap_or_default().to_owned();
            let mime = f["type"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            let size = f["size"].as_u64();
            Some(FileHandle::from_web(file_id, name, mime, size))
        })
        .collect()
}

impl Running {
    fn commit_drop_frame(&mut self, window: &Arc<Window>) {
        self.app.frame(0.0);
        if self.app.rt().files_held() {
            self.app.frame(0.0);
        }
        self.commit_requests(window);
        self.sync_input(false);
    }

    pub(super) fn handle_file_drop(&mut self, event: &rune_json::Value, window: &Arc<Window>) -> bool {
        match event["kind"].as_str() {
            Some("file_drag_over") => {
                let (at, mods, allowed) = {
                    let rt = self.app.rt();
                    (drag_point(rt, event), drag_mods(event), parse_effect_allowed(event["allowed"].as_str()))
                };
                let changed = {
                    let rt = self.app.rt_mut();
                    if rt.dragging_files() && !rt.dragging_text() {
                        rt.drag_files_to_with(at, mods, allowed)
                    } else {
                        rt.drag_file_handles_with(at, mods, allowed);
                        true
                    }
                };
                if changed {
                    self.commit_drop_frame(window);
                }
                let effect = format_drop_effect(self.app.rt().drop_feedback().and_then(|f| f.resolved_operation(mods)));
                sync_drop(&self.input.handle, effect);
                changed
            }
            Some("text_drag_over") => {
                let (at, mods, allowed) = {
                    let rt = self.app.rt();
                    (drag_point(rt, event), drag_mods(event), parse_effect_allowed(event["allowed"].as_str()))
                };
                let changed = {
                    let rt = self.app.rt_mut();
                    if rt.dragging_text() {
                        rt.drag_files_to_with(at, mods, allowed)
                    } else {
                        rt.drag_text_with(at, mods, allowed);
                        true
                    }
                };
                if changed {
                    self.commit_drop_frame(window);
                }
                let effect = format_drop_effect(self.app.rt().drop_feedback().and_then(|f| f.resolved_operation(mods)));
                sync_drop(&self.input.handle, effect);
                changed
            }
            Some("file_drag_leave") => {
                if !self.app.rt().dragging_files() {
                    return false;
                }
                self.app.rt_mut().drag_files_leave();
                self.commit_drop_frame(window);
                true
            }
            Some("file_drop") => {
                let (at, mods, allowed) = {
                    let rt = self.app.rt();
                    (drag_point(rt, event), drag_mods(event), parse_effect_allowed(event["allowed"].as_str()))
                };
                let handles = claim_drop_handles(&event["files"]);
                self.app.rt_mut().drop_file_handles_with(handles, at, mods, allowed, None);
                self.commit_drop_frame(window);
                let claimed = self.app.rt_mut().take_last_drop_claimed();
                sync_drop_claimed(&self.input.handle, claimed);
                true
            }
            Some("text_drop") => {
                let Some(text) = event["text"].as_str().filter(|s| !s.is_empty()) else {
                    if self.app.rt().dragging_files() {
                        self.app.rt_mut().drag_files_leave();
                        self.commit_drop_frame(window);
                    }
                    sync_drop_claimed(&self.input.handle, false);
                    return false;
                };
                let (at, mods, allowed) = {
                    let rt = self.app.rt();
                    (drag_point(rt, event), drag_mods(event), parse_effect_allowed(event["allowed"].as_str()))
                };
                self.app.rt_mut().drop_text_with(text, at, mods, allowed, None);
                self.commit_drop_frame(window);
                let claimed = self.app.rt_mut().take_last_drop_claimed();
                sync_drop_claimed(&self.input.handle, claimed);
                true
            }
            _ => false,
        }
    }
}
