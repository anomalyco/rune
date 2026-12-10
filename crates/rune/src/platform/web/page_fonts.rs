//! The app's fonts as the page's own (`FontFace`s in `document.fonts`), so the semantic mirror's
//! text lays out in the faces Rune draws: the browser's Find highlight lands on the glyphs, and a
//! link the pointer is over is where it's drawn. Shared once the first frame is up, from the
//! bytes Rune already has: nothing downloads twice.
//!
//! Also decodes fetched WOFF2 font bytes at the web loader boundary (rejecting malformed or
//! oversized containers cleanly) and watches `document.fonts` so browser/system fallback text
//! updates automatically when host-page CSS `@font-face` fonts finish loading.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::Arc;

use parley::fontique::{Blob, Collection, CollectionOptions, FontStyle};
use wasm_bindgen::{JsCast, prelude::*};

#[wasm_bindgen(module = "/src/platform/web/platform.js")]
extern "C" {
    #[wasm_bindgen(js_name = addFontFace)]
    fn add_font_face(family: &str, bytes: &[u8], weight: &str, style: &str);
}

/// Validates and decodes a fetched web font payload (TTF, OTF, TTC, or WOFF2) with strict size
/// bounds, logging a console warning and returning `None` for empty, oversized, or corrupt WOFF2
/// inputs.
pub(super) fn decode_fetched_font(url: &str, bytes: Vec<u8>, window: Option<&str>) -> Option<Vec<u8>> {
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
            Ok(sfnt) => Some(sfnt),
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
        Some(bytes)
    }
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
}

impl Drop for FontWatch {
    fn drop(&mut self) {
        self.dispose.call0(&JsValue::UNDEFINED).ok();
    }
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
            wasm_bindgen_futures::JsFuture::from(super::platform::next_idle(1000)).await.ok();
            share([font]);
        }
    });
}

/// Adds each font file's faces to the page under the family names Rune knows them by.
pub(super) fn share<'a>(fonts: impl IntoIterator<Item = &'a [u8]>) {
    let mut collection = Collection::new(CollectionOptions { shared: false, system_fonts: false });
    for bytes in fonts {
        let sfnt: Cow<'a, [u8]> = if crate::text::is_woff2(bytes) {
            let Ok(decoded) = crate::text::decode_woff2(bytes) else {
                continue;
            };
            Cow::Owned(decoded)
        } else {
            Cow::Borrowed(bytes)
        };
        let mut weight_buf = String::with_capacity(16);
        for (id, faces) in collection.register_fonts(Blob::new(Arc::new(sfnt.into_owned())), None) {
            let Some(family) = collection.family_name(id) else { continue };
            // A collection file's later faces would need their own file; its first is the one.
            for face in faces.iter().filter(|f| f.index() == 0) {
                weight_buf.clear();
                if let Some(r) = crate::text::face_weights::declared(family, face.weight().value()) {
                    write!(weight_buf, "{} {}", r.0, r.1).ok();
                } else if let Some(a) = face.axes().iter().find(|a| a.tag.to_be_bytes() == *b"wght") {
                    write!(weight_buf, "{} {}", a.min, a.max).ok();
                } else {
                    write!(weight_buf, "{}", face.weight().value()).ok();
                }
                let style = match face.style() { FontStyle::Normal => "normal", FontStyle::Italic => "italic", FontStyle::Oblique(_) => "oblique" };
                add_font_face(family, bytes, &weight_buf, style);
            }
        }
    }
}
