//! The app's fonts as the page's own (`FontFace`s in `document.fonts`), so the semantic mirror's
//! text lays out in the faces Rune draws: the browser's Find highlight lands on the glyphs, and a
//! link the pointer is over is where it's drawn. Shared once the first frame is up, from the
//! bytes Rune already has: nothing downloads twice.
//!
//! Also decodes fetched WOFF2 font bytes at the web loader boundary (rejecting malformed or
//! oversized containers cleanly) and watches `document.fonts` so browser/system fallback text
//! updates automatically when host-page CSS `@font-face` fonts finish loading.

use std::borrow::Cow;
use std::cell::RefCell;

use wasm_bindgen::{JsCast, prelude::*};

use super::web_math::page_fonts::{extract_face0_meta, write_weight_descriptor};

/// Cumulative synchronous decode time (ms) in a single turn before yielding a macrotask between
/// eager font decodes so concurrent WebGPU `requestAdapter` / `requestDevice` continuations
/// advance in parallel instead of stalling behind one multi-font microtask burst.
const EAGER_DECODE_YIELD_BUDGET_MS: f64 = 8.0;

/// Minimum elapsed time (ms) across a font fetch `await` indicating the browser already yielded
/// the main thread between turns so the decode budget resets cleanly.
const EAGER_AWAIT_RESET_MS: f64 = 1.0;

thread_local! {
    /// Fingerprints `(sfnt.len(), hash64)` of eager-fetched SFNT payloads already shared with
    /// `document.fonts` via compact wire bytes (`share_with_meta`), so post-Frame-1
    /// `share_later(self.r.fonts)` skips them instead of copying uncompressed SFNT back into JS.
    static SHARED_EAGER_SFNTS: RefCell<Vec<(usize, u64)>> = const { RefCell::new(Vec::new()) };
}

fn fnv1a_extend(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn sfnt_fingerprint(bytes: &[u8]) -> (usize, u64) {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    hash = fnv1a_extend(hash, &(bytes.len() as u64).to_le_bytes());
    let head_len = bytes.len().min(512);
    hash = fnv1a_extend(hash, &bytes[..head_len]);
    if bytes.len() > 512 {
        let mid_start = (bytes.len() / 2).saturating_sub(128).max(head_len);
        let mid_end = (mid_start + 256).min(bytes.len());
        hash = fnv1a_extend(hash, &bytes[mid_start..mid_end]);
    }
    if bytes.len() > 768 {
        let tail_start = bytes.len() - 256;
        hash = fnv1a_extend(hash, &bytes[tail_start..]);
    }
    (bytes.len(), hash)
}

fn mark_sfnt_shared(sfnt: &[u8]) {
    let fp = sfnt_fingerprint(sfnt);
    SHARED_EAGER_SFNTS.with(|shared| {
        let mut shared = shared.borrow_mut();
        if !shared.contains(&fp) {
            shared.push(fp);
        }
    });
}

fn is_sfnt_shared(sfnt: &[u8]) -> bool {
    let fp = sfnt_fingerprint(sfnt);
    SHARED_EAGER_SFNTS.with(|shared| shared.borrow().contains(&fp))
}

#[wasm_bindgen(module = "/src/platform/web/platform.js")]
extern "C" {
    #[wasm_bindgen(js_name = addFontFace)]
    fn add_font_face(family: &str, bytes: &[u8], weight: &str, style: &str);
}

/// A validated fetched font keeping its compact wire bytes (original WOFF2 when fetched as
/// WOFF2) alongside the decoded SFNT payload so `FontFace` receives compact WOFF2 while
/// `rune-text` registers the SFNT without a second WOFF2 decode.
pub(super) struct DecodedFetchedFont {
    wire: Option<Vec<u8>>,
    pub(super) sfnt: Vec<u8>,
}

impl DecodedFetchedFont {
    /// Original compact WOFF2 bytes when fetched as WOFF2, else the raw SFNT bytes.
    pub(super) fn wire_bytes(&self) -> &[u8] {
        self.wire.as_deref().unwrap_or(&self.sfnt)
    }

    /// Releases the compact wire buffer and returns the owned SFNT bytes for `rune-text`.
    pub(super) fn into_sfnt(self) -> Vec<u8> {
        drop(self.wire);
        self.sfnt
    }
}

/// Validates and decodes a fetched web font payload (TTF, OTF, TTC, or WOFF2) with strict size
/// bounds, keeping the compact WOFF2 wire bytes when the input was WOFF2 so `share_with_meta`
/// passes WOFF2 to `FontFace` instead of multi-MB uncompressed SFNT.
pub(super) fn decode_fetched_font_keep_wire(
    url: &str,
    bytes: Vec<u8>,
    window: Option<&str>,
) -> Option<DecodedFetchedFont> {
    if bytes.is_empty() || bytes.len() > crate::text::MAX_WOFF2_DECOMPRESSED_BYTES {
        let msg = format!(
            "font {url} rejected (size {} bytes exceeds limit {} bytes)",
            bytes.len(),
            crate::text::MAX_WOFF2_DECOMPRESSED_BYTES
        );
        web_sys::console::warn_1(&format!("rune: {msg}").into());
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Image,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::ImageFontLoadFailed,
            window,
            &msg,
        );
        return None;
    }
    if crate::text::is_woff2(&bytes) {
        match crate::text::decode_woff2(&bytes) {
            Ok(sfnt) => Some(DecodedFetchedFont { wire: Some(bytes), sfnt }),
            Err(err) => {
                let msg = format!("font {url} failed to decode WOFF2: {err}");
                web_sys::console::warn_1(&format!("rune: {msg}").into());
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Image,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::ImageFontLoadFailed,
                    window,
                    &msg,
                );
                None
            }
        }
    } else {
        Some(DecodedFetchedFont { wire: None, sfnt: bytes })
    }
}

/// Validates and decodes a fetched web font payload (TTF, OTF, TTC, or WOFF2) with strict size
/// bounds, logging a console warning and returning `None` for empty, oversized, or corrupt WOFF2
/// inputs.
pub(super) fn decode_fetched_font(url: &str, bytes: Vec<u8>, window: Option<&str>) -> Option<Vec<u8>> {
    decode_fetched_font_keep_wire(url, bytes, window).map(DecodedFetchedFont::into_sfnt)
}

/// Guard keeping a `document.fonts` watcher active while a web app is running so browser/system
/// fallback runs pick up host-page CSS `@font-face` fonts as soon as they finish loading.
pub(super) struct FontWatch {
    dispose: js_sys::Function,
    _cb: Closure<dyn FnMut()>,
}

impl FontWatch {
    pub(super) fn start(wake: impl Fn() + 'static) -> Self {
        let cb = Closure::<dyn FnMut()>::new(move || {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            crate::text::fonts::platform_face::bump_generation();
            wake();
        });
        let dispose = super::platform::watch_document_fonts(cb.as_ref().unchecked_ref());
        Self { dispose, _cb: cb }
    }

    /// Clones the JS dispose function for panic-time teardown without borrowing `Running`.
    pub(super) fn panic_dispose(&self) -> js_sys::Function {
        self.dispose.clone()
    }
}

impl Drop for FontWatch {
    fn drop(&mut self) {
        self.dispose.call0(&JsValue::UNDEFINED).ok();
    }
}

/// Fetches and decodes eager `App::font_url` fonts in deterministic registration order.
///
/// Shares each decoded face with `document.fonts` via compact wire bytes (`share_with_meta`)
/// when `share` is true so `FontFace` receives compact WOFF2 instead of copying uncompressed
/// SFNT back into JS on post-Frame-1 `share_later`, then drops the wire buffer immediately
/// before the next font decodes. Yields one macrotask between decodes whenever cumulative
/// synchronous decode work in the current turn exceeds [`EAGER_DECODE_YIELD_BUDGET_MS`] so
/// concurrent WebGPU `requestAdapter` / `requestDevice` continuations advance in parallel.
pub(super) async fn load_eager_fonts(
    fonts: Vec<(String, js_sys::Promise)>,
    share: bool,
) -> Vec<Vec<u8>> {
    let total = fonts.len();
    let mut loaded = Vec::with_capacity(total);
    let mut turn_work_ms = 0.0f64;
    for (idx, (url, font)) in fonts.into_iter().enumerate() {
        let await_start = super::input::performance_now();
        let fetched = wasm_bindgen_futures::JsFuture::from(font).await;
        let decode_start = super::input::performance_now();
        if decode_start - await_start > EAGER_AWAIT_RESET_MS {
            turn_work_ms = 0.0;
        }
        match fetched {
            Ok(bytes) => {
                let raw = js_sys::Uint8Array::new(&bytes).to_vec();
                if let Some(decoded) = decode_fetched_font_keep_wire(&url, raw, None) {
                    if share {
                        share_with_meta(decoded.wire_bytes(), &decoded.sfnt);
                        mark_sfnt_shared(&decoded.sfnt);
                    }
                    loaded.push(decoded.into_sfnt());
                }
                turn_work_ms += (super::input::performance_now() - decode_start).max(0.0);
                if idx + 1 < total && turn_work_ms > EAGER_DECODE_YIELD_BUDGET_MS {
                    super::yield_turn().await;
                    turn_work_ms = 0.0;
                }
            }
            Err(e) => {
                web_sys::console::warn_2(&format!("rune: font {url} did not load:").into(), &e);
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Image,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::ImageFontLoadFailed,
                    None,
                    format!("font {url} did not load: {e:?}"),
                );
            }
        }
    }
    loaded
}

/// [`share`] one font file at a time in the page's idle time (1 s at the latest each), so the
/// frames and reads that follow the first one aren't held behind it: shared at once, a page's
/// fonts held its first reads' answers back 34 ms.
pub(super) fn share_later(fonts: &'static [&'static [u8]]) {
    if fonts.is_empty() {
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        for &font in fonts {
            if is_sfnt_shared(font) {
                continue;
            }
            wasm_bindgen_futures::JsFuture::from(super::platform::next_idle(1000)).await.ok();
            share([font]);
        }
    });
}

/// Registers face 0 of a font with `document.fonts` using pre-decoded `sfnt` for metadata while
/// passing compact `wire_bytes` (original WOFF2 when available) to `FontFace`.
pub(super) fn share_with_meta(wire_bytes: &[u8], sfnt: &[u8]) {
    let Some(meta) = extract_face0_meta(sfnt) else {
        return;
    };
    let declared = crate::text::face_weights::declared(&meta.family, meta.weight);
    let mut weight_buf = String::with_capacity(16);
    write_weight_descriptor(&mut weight_buf, meta.weight, meta.wght_axis, declared);
    add_font_face(&meta.family, wire_bytes, &weight_buf, meta.style.as_css());
}

/// Adds each font file's face 0 to the page under the family name Rune knows it by, dropping any
/// temporary WOFF2 decode buffer before passing original WOFF2 bytes to `FontFace`.
pub(super) fn share<'a>(fonts: impl IntoIterator<Item = &'a [u8]>) {
    let mut weight_buf = String::with_capacity(16);
    for bytes in fonts {
        let sfnt: Cow<'a, [u8]> = if crate::text::is_woff2(bytes) {
            let Ok(decoded) = crate::text::decode_woff2(bytes) else {
                continue;
            };
            Cow::Owned(decoded)
        } else {
            Cow::Borrowed(bytes)
        };
        // A collection file's later faces would need their own file; its first is the one.
        let Some(meta) = extract_face0_meta(&sfnt) else {
            continue;
        };
        let declared = crate::text::face_weights::declared(&meta.family, meta.weight);
        write_weight_descriptor(&mut weight_buf, meta.weight, meta.wght_axis, declared);
        // Drop the temporary uncompressed SFNT buffer before JS copies `bytes` for `FontFace`.
        drop(sfnt);
        add_font_face(&meta.family, bytes, &weight_buf, meta.style.as_css());
    }
}
