//! `wasm-bindgen` host facade ([`JsEmbedHost`]) allowing browser JavaScript runtimes to mount
//! independent Rune canvas islands, send full trees or incremental patches, request layout rects,
//! receive events synchronously or via polling, and unmount cleanly.

use wasm_bindgen::prelude::*;

use crate::host::{EmbedHandle, EmbedOptions, mount_canvas};
use crate::json::{
    encode_event_json, encode_events_json, parse_command_json, parse_patch_json, parse_tree_json,
};
use crate::types::{NodeId, PatchError};

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct JsMountOptions {
    width: Option<f32>,
    height: Option<f32>,
    transparent: bool,
    fit_content_height: bool,
}

/// JavaScript-facing handle for one embedded Rune `<canvas>` island.
#[wasm_bindgen]
pub struct JsEmbedHost {
    handle: EmbedHandle,
}

#[wasm_bindgen]
impl JsEmbedHost {
    /// Mounts a new Rune island into `<canvas id="canvas_id">`.
    ///
    /// - `options_json`: optional JSON object `{ width?, height?, transparent?, fit_content_height? }`.
    /// - `on_event`: optional JS function called with each single-line JSON-encoded `EmbedEvent`.
    ///   When omitted, events buffer until [`Self::drain_events`] is called.
    #[wasm_bindgen(constructor)]
    pub fn mount(
        canvas_id: &str,
        options_json: Option<String>,
        on_event: Option<js_sys::Function>,
    ) -> Result<JsEmbedHost, JsValue> {
        let mut opts = EmbedOptions::new();
        if let Some(raw) = options_json
            && !raw.trim().is_empty()
        {
            let parsed: JsMountOptions = serde_json::from_str(&raw)
                .map_err(|e| js_err(format_args!("invalid mount options JSON: {e}")))?;
            if let (Some(w), Some(h)) = (parsed.width, parsed.height) {
                opts = opts.size(w, h);
            }
            opts = opts
                .transparent(parsed.transparent)
                .fit_content_height(parsed.fit_content_height);
        }

        let handle = mount_canvas(canvas_id, opts).map_err(|e| JsValue::from_str(&e))?;
        if let Some(cb) = on_event {
            handle.set_local_on_event(move |ev| {
                if let Ok(json) = encode_event_json(&ev) {
                    let arg = JsValue::from_str(&json);
                    drop(cb.call1(&JsValue::NULL, &arg));
                }
            });
        }
        Ok(JsEmbedHost { handle })
    }

    /// Replaces the entire retained element tree from a JSON-encoded `TreeSpec`.
    pub fn send_tree(&self, tree_json: &str) -> Result<(), JsValue> {
        let tree = parse_tree_json(tree_json).map_err(patch_err_to_js)?;
        self.handle.replace_tree(tree);
        Ok(())
    }

    /// Applies an incremental JSON-encoded `Patch` (`{"ops":[...]}`).
    pub fn apply_patch(&self, patch_json: &str) -> Result<(), JsValue> {
        let patch = parse_patch_json(patch_json).map_err(patch_err_to_js)?;
        self.handle.apply_patch(patch);
        Ok(())
    }

    /// Parses and dispatches a canonical JSON-encoded `HostCommand`.
    ///
    /// Returns `false` when the command was `{"cmd":"unmount"}`.
    pub fn dispatch(&self, command_json: &str) -> Result<bool, JsValue> {
        let cmd = parse_command_json(command_json).map_err(patch_err_to_js)?;
        Ok(self.handle.dispatch(cmd))
    }

    /// Replaces the watched layout-rect node IDs from a JSON array of numbers (`[1, 2, 3]`).
    pub fn want_rects(&self, ids_json: &str) -> Result<(), JsValue> {
        let ids: Vec<NodeId> = serde_json::from_str(ids_json)
            .map_err(|e| js_err(format_args!("invalid want_rects JSON: {e}")))?;
        self.handle.want_rects(ids);
        Ok(())
    }

    /// Drains buffered events as a JSON array string (`[...]`).
    pub fn drain_events(&self) -> Result<String, JsValue> {
        let events = self.handle.drain_events();
        encode_events_json(&events).map_err(patch_err_to_js)
    }

    /// Number of buffered events dropped after hitting the queue capacity.
    pub fn dropped_events(&self) -> u64 {
        self.handle.dropped_events()
    }

    /// Whether this canvas island handle is still active.
    pub fn is_mounted(&self) -> bool {
        self.handle.is_mounted()
    }

    /// Unmounts this `<canvas>` island without disturbing sibling islands on the page.
    pub fn unmount(&self) {
        self.handle.unmount();
    }
}

/// Converts a codec failure into a JS exception string, kept out of line so the hot
/// `send_tree` / `apply_patch` / `dispatch` / `drain_events` bodies stay small.
#[cold]
#[inline(never)]
fn patch_err_to_js(e: PatchError) -> JsValue {
    JsValue::from_str(&e.to_string())
}

/// Builds a JS exception string from a formatted message, kept out of line like [`patch_err_to_js`].
#[cold]
#[inline(never)]
fn js_err(message: std::fmt::Arguments<'_>) -> JsValue {
    JsValue::from_str(&message.to_string())
}

impl Drop for JsEmbedHost {
    fn drop(&mut self) {
        self.handle.unmount();
    }
}
