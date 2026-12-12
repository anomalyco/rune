//! Low-level `wasm-bindgen` bindings and RAII timer/worker handles over `src/web.js` for the
//! browser `mermaid.wasm` `RW01` Blob Web Worker.

use std::hash::{Hash, Hasher};

use rune::{Color, TextStyle};

use crate::DiagramStyle;
use crate::canvas::Scene;
use crate::canvas::model::Hover;
use crate::error::MermaidError;
use crate::measure::base_font_fingerprint;
use crate::web_state::JobKey;
use crate::wire::worker::{
    FenceKey, MeasureQuery, SuppliedMeasure, WorkerRequest, encode_rw01_request,
    encode_worker_request,
};
use crate::wire::{FLAG_GROWING, FLAG_RESET_FENCE_SLOT, FLAG_USE_FENCE_SLOT, encode_style_request};

use js_sys::{Uint8Array, WebAssembly};
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

#[wasm_bindgen(module = "/src/web.js")]
extern "C" {
    #[wasm_bindgen(js_name = registerMermaidPageLifecycle)]
    pub(crate) fn register_page_lifecycle_js(
        on_page_hide: &js_sys::Function,
        on_page_show: &js_sys::Function,
    );

    #[wasm_bindgen(js_name = supportsMermaidWorker)]
    pub(crate) fn supports_mermaid_worker_js() -> bool;

    #[wasm_bindgen(js_name = spawnMermaidWorker)]
    pub(crate) fn spawn_mermaid_worker_js(
        module: &WebAssembly::Module,
        on_ready: &js_sys::Function,
        on_init_err: &js_sys::Function,
        on_reply: &js_sys::Function,
        on_error: &js_sys::Function,
    ) -> JsValue;

    #[wasm_bindgen(js_name = postMermaidWorkerRequest)]
    pub(crate) fn post_mermaid_worker_request_js(handle: &JsValue, frame: &[u8]) -> bool;

    #[wasm_bindgen(js_name = terminateMermaidWorker)]
    pub(crate) fn terminate_mermaid_worker_js(handle: &JsValue);

    #[wasm_bindgen(js_name = scheduleMermaidTimer)]
    pub(crate) fn schedule_mermaid_timer_js(ms: i32, callback: &js_sys::Function) -> i32;

    #[wasm_bindgen(js_name = cancelMermaidTimer)]
    pub(crate) fn cancel_mermaid_timer_js(id: i32);

    #[wasm_bindgen(js_name = nowMermaidMs)]
    pub(crate) fn now_mermaid_ms_js() -> f64;
}

/// Defers dropping retired `wasm_bindgen::Closure` objects onto the next microtask so callbacks
/// that synchronously dispose or replace their owner never free their own active JS->Wasm frame.
pub(crate) fn defer_drop<T: 'static>(value: T) {
    wasm_bindgen_futures::spawn_local(async move {
        drop(value);
    });
}

pub(crate) struct ActiveTimer {
    id: i32,
    cb: Option<Closure<dyn FnMut()>>,
}

impl ActiveTimer {
    pub(crate) fn arm(ms: i32, f: impl FnOnce() + 'static) -> Self {
        let mut cell = Some(f);
        let cb = Closure::<dyn FnMut()>::new(move || {
            if let Some(run) = cell.take() {
                run();
            }
        });
        let id = schedule_mermaid_timer_js(ms, cb.as_ref().unchecked_ref());
        Self { id, cb: Some(cb) }
    }
}

impl Drop for ActiveTimer {
    fn drop(&mut self) {
        cancel_mermaid_timer_js(self.id);
        if let Some(cb) = self.cb.take() {
            defer_drop(cb);
        }
    }
}

pub(crate) struct WorkerClosures {
    pub(crate) _on_ready: Closure<dyn FnMut()>,
    pub(crate) _on_init_err: Closure<dyn FnMut()>,
    pub(crate) _on_reply: Closure<dyn FnMut(Uint8Array, bool)>,
    pub(crate) _on_error: Closure<dyn FnMut()>,
}

pub(crate) struct LiveWorker {
    pub(crate) worker_id: u64,
    pub(crate) handle: JsValue,
    pub(crate) closures: Option<WorkerClosures>,
}

impl Drop for LiveWorker {
    fn drop(&mut self) {
        terminate_mermaid_worker_js(&self.handle);
        if let Some(closures) = self.closures.take() {
            defer_drop(closures);
        }
    }
}

#[derive(Clone)]
pub(crate) struct PendingJob {
    pub(crate) src: String,
    pub(crate) style: DiagramStyle,
    pub(crate) hover: Option<(Hover, Color)>,
    pub(crate) growing: bool,
    pub(crate) fence: Option<FenceKey>,
    pub(crate) reset_slot: bool,
    pub(crate) font_epoch: u64,
    pub(crate) module_gen: u64,
    pub(crate) rounds: u8,
    pub(crate) deadline_ms: Option<f64>,
    pub(crate) last_missing_sig: Option<(usize, u64)>,
    pub(crate) diagram_hint: String,
}

pub(crate) struct PendingMeasureTask {
    pub(crate) worker_id: u64,
    pub(crate) req_id: u32,
    pub(crate) base_font: TextStyle,
    pub(crate) expected_font_epoch: u64,
    pub(crate) queries: Vec<MeasureQuery>,
}

pub(crate) struct CompletedJob {
    pub(crate) key: JobKey,
    pub(crate) src: String,
    pub(crate) style: DiagramStyle,
    pub(crate) hover: Option<(Hover, Color)>,
    pub(crate) growing: bool,
    pub(crate) font_epoch: u64,
    pub(crate) module_gen: u64,
    pub(crate) result: Result<Scene, MermaidError>,
}

pub(crate) fn extends_lines(prev: &str, src: &str) -> bool {
    !prev.is_empty()
        && src.starts_with(prev)
        && matches!(src.as_bytes().get(prev.len()), Some(b'\n' | b'\r'))
}

pub(crate) fn queries_signature(queries: &[MeasureQuery]) -> (usize, u64) {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    queries.hash(&mut h);
    (queries.len(), h.finish())
}

pub(crate) fn build_render_request(
    job: &PendingJob,
    supplied: Vec<SuppliedMeasure>,
) -> Option<Vec<u8>> {
    let mut style_bytes = Vec::with_capacity(256);
    encode_style_request(&job.style, job.hover, None, &mut style_bytes).ok()?;
    let mut flags = if job.growing { FLAG_GROWING } else { 0 };
    if job.fence.is_some() {
        flags |= FLAG_USE_FENCE_SLOT;
        if job.reset_slot {
            flags |= FLAG_RESET_FENCE_SLOT;
        }
    }
    let req = WorkerRequest::RenderScene {
        flags,
        font_epoch: job.font_epoch,
        base_font_fp: base_font_fingerprint(job.style.font),
        fence: job.fence,
        src: job.src.clone(),
        style_bytes,
        supplied,
    };
    let mut payload = Vec::with_capacity(job.src.len() + 512);
    encode_worker_request(&req, &mut payload).ok()?;
    Some(payload)
}

pub(crate) fn send_supplied_chunks(
    handle: &JsValue,
    font_epoch: u64,
    supplied: &[SuppliedMeasure],
    mut alloc_aux_id: impl FnMut() -> u32,
) -> bool {
    let mut chunk_start = 0usize;
    while chunk_start < supplied.len() {
        let mut chunk_end = supplied.len();
        let mut encoded = Vec::new();
        loop {
            let req = WorkerRequest::SupplyMeasures {
                font_epoch,
                supplied: supplied[chunk_start..chunk_end].to_vec(),
            };
            if encode_worker_request(&req, &mut encoded).is_ok() {
                break;
            }
            if chunk_end - chunk_start <= 1 {
                return false;
            }
            chunk_end = chunk_start + (chunk_end - chunk_start) / 2;
        }
        let aux_id = alloc_aux_id();
        let Some(frame) = encode_rw01_request(aux_id, &encoded) else {
            return false;
        };
        if !post_mermaid_worker_request_js(handle, &frame) {
            return false;
        }
        chunk_start = chunk_end;
    }
    true
}
