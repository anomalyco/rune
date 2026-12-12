//! Bounded browser fetch enforcing the 16 MiB decoded-byte limit, `\0asm` header validation,
//! `WebAssembly.compile`, and export/import ABI classification for `mermaid.wasm`.

use js_sys::{ArrayBuffer, Reflect, Uint8Array, WebAssembly};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Headers, ReadableStreamDefaultReader, RequestInit, RequestMode, Response};

use crate::web_state::{
    MAX_WASM_BYTES, MIN_WASM_BYTES, ModuleAbi, classify_module_abi, is_supported_import,
    is_valid_wasm_header, required_export_bit,
};

#[derive(Clone)]
pub(crate) struct CompiledModule {
    pub(crate) module: WebAssembly::Module,
    pub(crate) abi: ModuleAbi,
}

fn validate_compiled_module(module: &WebAssembly::Module) -> Option<ModuleAbi> {
    let exports = WebAssembly::Module::exports(module);
    let mut mask = 0u32;
    for i in 0..exports.length() {
        let entry = exports.get(i);
        let Some(name) = Reflect::get(&entry, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
        else {
            continue;
        };
        let Some(kind) = Reflect::get(&entry, &JsValue::from_str("kind"))
            .ok()
            .and_then(|v| v.as_string())
        else {
            continue;
        };
        mask |= required_export_bit(&name, &kind);
    }

    let imports = WebAssembly::Module::imports(module);
    let import_count = imports.length() as usize;
    let mut all_supported = true;
    for i in 0..imports.length() {
        let entry = imports.get(i);
        let module_name = Reflect::get(&entry, &JsValue::from_str("module"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        let name = Reflect::get(&entry, &JsValue::from_str("name"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        let kind = Reflect::get(&entry, &JsValue::from_str("kind"))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default();
        if !is_supported_import(&module_name, &name, &kind) {
            all_supported = false;
            break;
        }
    }
    classify_module_abi(mask, import_count, all_supported)
}

fn is_html_content_type(headers: &Headers) -> bool {
    let Ok(Some(raw)) = headers.get("content-type") else {
        return false;
    };
    let mime = raw
        .split_once(';')
        .map_or(raw.as_str(), |(head, _)| head)
        .trim();
    mime.eq_ignore_ascii_case("text/html") || mime.eq_ignore_ascii_case("application/xhtml+xml")
}

fn declared_content_length(headers: &Headers) -> Option<u64> {
    let Ok(Some(raw)) = headers.get("content-length") else {
        return None;
    };
    raw.split(',')
        .filter_map(|part| part.trim().parse::<u64>().ok())
        .max()
}

fn has_content_encoding(headers: &Headers) -> bool {
    headers
        .get("content-encoding")
        .ok()
        .flatten()
        .is_some_and(|v| {
            let trimmed = v.trim();
            !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("identity")
        })
}

async fn read_response_bounded(response: &Response, limit: usize) -> Option<Vec<u8>> {
    let Some(body) = response.body() else {
        let ab_promise = response.array_buffer().ok()?;
        let buf: ArrayBuffer = JsFuture::from(ab_promise).await.ok()?.dyn_into().ok()?;
        let total = buf.byte_length() as usize;
        if total < MIN_WASM_BYTES || total > limit {
            return None;
        }
        let mut out = vec![0u8; total];
        Uint8Array::new(&buf).copy_to(&mut out);
        return Some(out);
    };
    let reader: ReadableStreamDefaultReader = body.get_reader().dyn_into().ok()?;
    let mut out = Vec::new();
    loop {
        let chunk_val = match JsFuture::from(reader.read()).await {
            Ok(v) => v,
            Err(_) => {
                drop(reader.cancel());
                reader.release_lock();
                return None;
            }
        };
        let done = Reflect::get(&chunk_val, &JsValue::from_str("done"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if done {
            reader.release_lock();
            break;
        }
        let Ok(val) = Reflect::get(&chunk_val, &JsValue::from_str("value")) else {
            drop(reader.cancel());
            reader.release_lock();
            return None;
        };
        if val.is_undefined() || val.is_null() {
            continue;
        }
        let Ok(chunk) = val.dyn_into::<Uint8Array>() else {
            drop(reader.cancel());
            reader.release_lock();
            return None;
        };
        let chunk_len = chunk.length() as usize;
        if out.len().saturating_add(chunk_len) > limit {
            drop(reader.cancel());
            reader.release_lock();
            return None;
        }
        if chunk_len > 0 {
            let prev = out.len();
            out.resize(prev + chunk_len, 0);
            chunk.copy_to(&mut out[prev..]);
        }
    }
    Some(out)
}

pub(crate) async fn fetch_and_compile(url: String) -> Option<CompiledModule> {
    let window = web_sys::window()?;
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_mode(RequestMode::Cors);

    let fetch_promise = window.fetch_with_str_and_init(&url, &init);
    let resp_val = JsFuture::from(fetch_promise).await.ok()?;
    let response: Response = resp_val.dyn_into().ok()?;
    if !response.ok() {
        return None;
    }

    let headers = response.headers();
    if is_html_content_type(&headers) {
        return None;
    }

    // Fast-reject declared uncompressed bodies outside [MIN_WASM_BYTES, MAX_WASM_BYTES], then
    // always stream decoded bytes through `read_response_bounded` so compressed responses can
    // never bypass the 16 MiB decoded limit (unlike `WebAssembly.compileStreaming`).
    if !has_content_encoding(&headers)
        && let Some(len) = declared_content_length(&headers)
        && (len < MIN_WASM_BYTES as u64 || len > MAX_WASM_BYTES as u64)
    {
        return None;
    }

    let bytes = read_response_bounded(&response, MAX_WASM_BYTES).await?;
    if !is_valid_wasm_header(&bytes, bytes.len()) {
        return None;
    }
    let js_bytes = Uint8Array::from(bytes.as_slice());
    let compile_promise = WebAssembly::compile(js_bytes.as_ref());
    let module = JsFuture::from(compile_promise)
        .await
        .ok()?
        .dyn_into::<WebAssembly::Module>()
        .ok()?;
    validate_compiled_module(&module).map(|abi| CompiledModule { module, abi })
}
