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
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use wasm_bindgen::{JsCast, prelude::*};

use super::web_math::page_fonts::{extract_face0_meta, write_weight_descriptor};

/// Cumulative synchronous decode time (ms) in a single turn before yielding a macrotask between
/// eager font decodes so concurrent WebGPU `requestAdapter` / `requestDevice` continuations
/// advance in parallel instead of stalling behind one multi-font microtask burst.
const EAGER_DECODE_YIELD_BUDGET_MS: f64 = 8.0;

/// Minimum elapsed time (ms) across a font fetch `await` indicating the browser already yielded
/// the main thread between turns so the decode budget resets cleanly.
const EAGER_AWAIT_RESET_MS: f64 = 1.0;

/// Per-startup set of eager SFNT payloads whose compact wire bytes were already registered with
/// `document.fonts` via `share_with_meta`. Keyed by exact full-buffer `blake3` digest + length
/// and scoped to a monotonic startup `generation` so abandoned or torn-down launches never leak
/// state across startups, and any face whose wire registration failed still falls back to
/// `share_later`.
struct EagerSharedState {
    next_generation: u64,
    active: Option<(u64, Vec<(usize, [u8; 32])>)>,
}

thread_local! {
    static EAGER_SHARED: RefCell<EagerSharedState> =
        const { RefCell::new(EagerSharedState { next_generation: 0, active: None }) };
}

fn sfnt_digest(sfnt: &[u8]) -> (usize, [u8; 32]) {
    (sfnt.len(), *rune_core::blake3::hash(sfnt).as_bytes())
}

/// Starts a fresh per-startup eager-font registration batch, discarding any leftover entries from
/// a previous launch or teardown.
pub(super) fn begin_eager_batch() -> u64 {
    EAGER_SHARED.with(|state| {
        let mut state = state.borrow_mut();
        state.next_generation = state.next_generation.wrapping_add(1);
        let generation = state.next_generation;
        state.active = Some((generation, Vec::new()));
        generation
    })
}

/// Clears the active eager-font registration batch if it still belongs to `generation`.
pub(super) fn clear_eager_batch(generation: u64) {
    EAGER_SHARED.with(|state| {
        let mut state = state.borrow_mut();
        if state.active.as_ref().is_some_and(|(active_gen, _)| *active_gen == generation) {
            state.active = None;
        }
    });
}

fn record_eager_shared(generation: u64, sfnt: &[u8]) {
    let digest = sfnt_digest(sfnt);
    EAGER_SHARED.with(|state| {
        let mut state = state.borrow_mut();
        if let Some((active_gen, entries)) = state.active.as_mut()
            && *active_gen == generation
        {
            entries.push(digest);
        }
    });
}

fn take_eager_shared() -> Vec<(usize, [u8; 32])> {
    EAGER_SHARED.with(|state| state.borrow_mut().active.take().map_or_else(Vec::new, |(_, entries)| entries))
}

#[wasm_bindgen(module = "/src/platform/web/platform.js")]
extern "C" {
    #[wasm_bindgen(catch, js_name = addFontFace)]
    fn add_font_face(family: &str, bytes: &[u8], weight: &str, style: &str, notify: bool) -> Result<(), JsValue>;
    #[wasm_bindgen(catch, js_name = addFontFaceUrl)]
    fn add_font_face_url(family: &str, url: &str, weight: &str, style: &str) -> Result<(), JsValue>;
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
                let msg = if cfg!(feature = "web-platform-text") {
                    format!("font {url} failed to decode WOFF2 ({err}); under web-platform-text, use App::css_font_url(family, url) or a page @font-face rule")
                } else {
                    format!("font {url} failed to decode WOFF2: {err}")
                };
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

/// Guard keeping a `document.fonts` watcher active while a web app is running so browser/system
/// fallback runs pick up host-page CSS `@font-face` fonts as soon as they finish loading.
pub(super) struct FontWatch {
    dispose: js_sys::Function,
    _panic_cleanup: super::panic_hook::CleanupGuard,
    _cb: Closure<dyn FnMut()>,
}

impl FontWatch {
    pub(super) fn start(wake: impl Fn() + 'static) -> Self {
        let cb = Closure::<dyn FnMut()>::new(move || {
            if super::panic_hook::is_panicked() {
                return;
            }
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            crate::text::fonts::platform_face::bump_generation();
            wake();
        });
        let dispose = super::platform::watch_document_fonts(cb.as_ref().unchecked_ref());
        let cleanup_dispose = dispose.clone();
        let _panic_cleanup = super::panic_hook::register_cleanup(move || {
            cleanup_dispose.call0(&JsValue::UNDEFINED).ok();
        });
        Self { dispose, _panic_cleanup, _cb: cb }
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
/// Aborts and clears its per-startup batch without touching DOM fonts if `quitting` becomes set.
pub(super) async fn load_eager_fonts(
    fonts: Vec<(String, js_sys::Promise)>,
    share: bool,
    generation: u64,
    quitting: &AtomicBool,
    window_key: Option<&str>,
) -> Option<Vec<Vec<u8>>> {
    let total = fonts.len();
    let mut loaded = Vec::with_capacity(total);
    let mut turn_work_ms = 0.0f64;
    for (idx, (url, font)) in fonts.into_iter().enumerate() {
        if quitting.load(Ordering::Acquire) {
            clear_eager_batch(generation);
            return None;
        }
        let await_start = super::input::performance_now();
        let fetched = rune_core::web_promise::JsFuture::from(font).await;
        if quitting.load(Ordering::Acquire) {
            clear_eager_batch(generation);
            return None;
        }
        let decode_start = super::input::performance_now();
        if decode_start - await_start > EAGER_AWAIT_RESET_MS {
            turn_work_ms = 0.0;
        }
        match fetched {
            Ok(bytes) => {
                let raw = js_sys::Uint8Array::new(&bytes).to_vec();
                if let Some(decoded) = decode_fetched_font_keep_wire(&url, raw, window_key) {
                    if quitting.load(Ordering::Acquire) {
                        clear_eager_batch(generation);
                        return None;
                    }
                    let platform_only = cfg!(feature = "web-platform-text");
                    if (share || platform_only)
                        && share_with_meta(decoded.wire_bytes(), &decoded.sfnt)
                        && !platform_only
                    {
                        record_eager_shared(generation, &decoded.sfnt);
                    }
                    if !platform_only {
                        loaded.push(decoded.into_sfnt());
                    }
                }
                turn_work_ms += (super::input::performance_now() - decode_start).max(0.0);
                if idx + 1 < total && turn_work_ms > EAGER_DECODE_YIELD_BUDGET_MS {
                    super::yield_turn().await;
                    if quitting.load(Ordering::Acquire) {
                        clear_eager_batch(generation);
                        return None;
                    }
                    turn_work_ms = 0.0;
                }
            }
            Err(e) => {
                web_sys::console::warn_2(&format!("rune: font {url} did not load:").into(), &e);
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Image,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::ImageFontLoadFailed,
                    window_key,
                    format!("font {url} did not load: {e:?}"),
                );
            }
        }
    }
    if quitting.load(Ordering::Acquire) {
        clear_eager_batch(generation);
        return None;
    }
    Some(loaded)
}

/// [`share`] one font file at a time in the page's idle time (1 s at the latest each), so the
/// frames and reads that follow the first one aren't held behind it: shared at once, a page's
/// fonts held its first reads' answers back 34 ms.
pub(super) fn share_later(fonts: &'static [&'static [u8]], shared: Arc<crate::app::SharedCore>) {
    let mut shared_eager = take_eager_shared();
    if fonts.is_empty() {
        return;
    }
    rune_core::web_promise::spawn_local(async move {
        for &font in fonts {
            if shared.quitting.load(Ordering::Acquire) {
                return;
            }
            if !shared_eager.is_empty() {
                let digest = sfnt_digest(font);
                if let Some(pos) = shared_eager.iter().position(|entry| *entry == digest) {
                    shared_eager.swap_remove(pos);
                    continue;
                }
            }
            rune_core::web_promise::JsFuture::from(super::platform::next_idle(1000)).await.ok();
            if shared.quitting.load(Ordering::Acquire) {
                return;
            }
            share([font]);
        }
    });
}

/// Registers face 0 of a font with `document.fonts` using pre-decoded `sfnt` for metadata while
/// passing compact `wire_bytes` (original WOFF2 when available) to `FontFace`. Returns `true`
/// when metadata extraction and `addFontFace` both succeeded.
pub(super) fn share_with_meta(wire_bytes: &[u8], sfnt: &[u8]) -> bool {
    let Some(meta) = extract_face0_meta(sfnt) else {
        return false;
    };
    let declared = crate::text::face_weights::declared(&meta.family, meta.weight);
    let mut weight_buf = String::with_capacity(16);
    write_weight_descriptor(&mut weight_buf, meta.weight, meta.wght_axis, declared);
    add_font_face(&meta.family, wire_bytes, &weight_buf, meta.style.as_css(), cfg!(feature = "web-platform-text")).is_ok()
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
        add_font_face(&meta.family, bytes, &weight_buf, meta.style.as_css(), cfg!(feature = "web-platform-text")).ok();
    }
}

/// Registers a CSS `FontFace` by URL in `document.fonts` without downloading or decoding bytes in
/// Wasm (`App::css_font_url` and `web-platform-text`).
pub(super) fn register_css_font_url(family: &str, url: &str, weight: &str, style: &str) {
    if let Err(err) = add_font_face_url(family, url, weight, style) {
        web_sys::console::warn_2(
            &format!("rune: CSS font {family} ({url}) could not be registered:").into(),
            &err,
        );
    }
}

/// Registers every `(family, url, weight, style)` entry from `App::css_font_url` /
/// `App::css_font_url_with` with `document.fonts`.
pub(super) fn register_css_font_urls(entries: &[(String, String, String, String)]) {
    for (family, url, weight, style) in entries {
        register_css_font_url(family, url, weight, style);
    }
}

/// Registers a [`LazyFont`](crate::LazyFont) with `document.fonts` when it carries a family name
/// (used under `web-platform-text` so WOFF2/SFNT files load directly through the browser).
#[cfg(feature = "web-platform-text")]
pub(super) fn register_lazy_as_css_font(font: &crate::text::LazyFont) -> bool {
    let Some(family) = font.family.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let url = font.url.trim();
    if url.is_empty() {
        return true;
    }
    let mut weight = String::new();
    if let Some(range) = &font.weight {
        use std::fmt::Write as _;
        if (range.start() - range.end()).abs() < f32::EPSILON {
            write!(weight, "{}", range.start()).ok();
        } else {
            write!(weight, "{} {}", range.start(), range.end()).ok();
        }
    }
    let style = match font.italic {
        Some(true) => "italic",
        Some(false) => "normal",
        None => "",
    };
    register_css_font_url(family, url, &weight, style);
    true
}
