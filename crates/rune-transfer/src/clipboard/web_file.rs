#![forbid(unsafe_code)]

//! [`WebFile`]: a browser `File` a paste or drop offered the focused field on the web.
use std::sync::Arc;
#[cfg(target_arch = "wasm32")]
use std::sync::OnceLock;

/// The most files one paste or drop offers; the rest are left out.
pub const MAX_WEB_FILES: usize = 32;

/// Host-provided JavaScript bridge operations for [`WebFile`] on `wasm32`.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
pub struct WebFileOps {
    pub claim_web_file: fn(u32) -> bool,
    pub web_file: fn(u32) -> wasm_bindgen::JsValue,
    pub release_web_file: fn(u32),
    pub read_web_file: fn(u32, u32) -> js_sys::Promise,
}

#[cfg(target_arch = "wasm32")]
static WEB_FILE_OPS: OnceLock<WebFileOps> = OnceLock::new();

/// Registers the browser bridge operations used by [`WebFile`] on `wasm32`.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)]
pub fn register_ops(ops: WebFileOps) {
    let _ = WEB_FILE_OPS.set(ops);
}

/// A browser `File` that a paste or drop offered the focused field on the web, from
/// [`ClipboardContent::web_files`](crate::ClipboardContent::web_files). It holds the file's
/// name, type and size, not its bytes and never a path: nothing is read until the app calls
/// `read`, and the page keeps the handle for as long as any clone lives, letting go of it when
/// the last one drops. There is no cap on handles an app keeps: the app bounds what it holds.
/// Native platforms offer none (their pastes and drops carry paths).
///
/// Debug output shows only its type and size.
#[derive(Clone)]
pub struct WebFile(Arc<Inner>);
struct Inner {
    id: u32,
    name: String,
    mime: String,
    size: u64,
}

impl WebFile {
    #[doc(hidden)]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub fn new(id: u32, name: String, mime: String, size: u64) -> Self {
        Self(Arc::new(Inner {
            id,
            name,
            mime,
            size,
        }))
    }
    /// The file's name as the browser gives it, without any folder.
    pub fn name(&self) -> &str {
        &self.0.name
    }
    /// Its MIME type as the browser guessed it, empty when unknown.
    pub fn mime(&self) -> &str {
        &self.0.mime
    }
    /// Its size in bytes.
    pub fn size(&self) -> u64 {
        self.0.size
    }

    /// Reads the file's bytes, or `None` when it is larger than `max` bytes or the browser
    /// can't read it (the file was moved or deleted since it was dropped, say).
    #[cfg(target_arch = "wasm32")]
    pub async fn read(&self, max: usize) -> Option<Vec<u8>> {
        use wasm_bindgen::JsCast;
        let ops = WEB_FILE_OPS.get()?;
        let promise = (ops.read_web_file)(self.0.id, u32::try_from(max).unwrap_or(u32::MAX));
        let bytes = wasm_bindgen_futures::JsFuture::from(promise)
            .await
            .ok()?
            .dyn_into::<js_sys::Uint8Array>()
            .ok()?;
        (bytes.length() as usize <= max).then(|| bytes.to_vec())
    }
    /// The browser's `File` object, to upload or hand to page JavaScript without copying it
    /// into wasm memory. The page holds it while this `WebFile` (or a clone) lives.
    #[cfg(target_arch = "wasm32")]
    pub fn js_file(&self) -> Option<wasm_bindgen::JsValue> {
        let ops = WEB_FILE_OPS.get()?;
        Some((ops.web_file)(self.0.id)).filter(|f| !f.is_undefined())
    }
}
impl PartialEq for WebFile {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}
impl Eq for WebFile {}
impl std::fmt::Debug for WebFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebFile")
            .field("mime", &self.0.mime)
            .field("size", &self.0.size)
            .finish()
    }
}
impl Drop for Inner {
    fn drop(&mut self) {
        #[cfg(target_arch = "wasm32")]
        if let Some(ops) = WEB_FILE_OPS.get() {
            (ops.release_web_file)(self.id);
        }
    }
}

/// The handles a page's paste or drop event listed: `[{ id, name, type, size }]`, at most
/// [`MAX_WEB_FILES`].
#[doc(hidden)]
#[cfg_attr(not(any(test, target_arch = "wasm32")), allow(dead_code))]
pub fn from_event(files: &serde_json::Value) -> Vec<WebFile> {
    let Some(files) = files.as_array() else {
        return Vec::new();
    };
    files
        .iter()
        .take(MAX_WEB_FILES)
        .filter_map(|f| {
            let id = u32::try_from(f["id"].as_u64()?).ok()?;
            // Take the page's handle now, while the event is handled: one Rust doesn't claim is
            // let go of as soon as the event returns.
            #[cfg(target_arch = "wasm32")]
            if !WEB_FILE_OPS
                .get()
                .is_some_and(|ops| (ops.claim_web_file)(id))
            {
                return None;
            }
            let text = |k: &str| f[k].as_str().unwrap_or_default().to_owned();
            Some(WebFile::new(
                id,
                text("name"),
                text("type"),
                f["size"].as_u64().unwrap_or(0),
            ))
        })
        .collect()
}
