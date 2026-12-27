//! Fetches the faces a page adds once its first frame is up (see `text::full_faces`): the full
//! Inter faces on demand once shaped text uses the bundled cut-Inter faces or explicitly names
//! Inter, and `App::font_url_later`'s fonts.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(feature = "embedded-sans", not(feature = "web-platform-text")))]
use wasm_bindgen::prelude::*;

#[cfg(all(feature = "embedded-sans", not(feature = "web-platform-text")))]
#[wasm_bindgen]
extern "C" {
    /// The URL of the app's `app.js`, which a web build serves the faces beside.
    #[wasm_bindgen(thread_local_v2, js_namespace = ["import", "meta"], js_name = url)]
    static MODULE_URL: String;
}

static STARTED: AtomicBool = AtomicBool::new(false);
static ON_DEMAND_INSTALLED: AtomicBool = AtomicBool::new(false);
#[cfg(all(feature = "embedded-sans", not(feature = "web-platform-text")))]
static INTER_FETCHED: AtomicBool = AtomicBool::new(false);

/// Starts the all-or-none full Inter fetch batch at most once per page.
#[cfg(all(feature = "embedded-sans", not(feature = "web-platform-text")))]
fn start_embedded_inter_fetch(
    base: &str,
    window_key: Option<String>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    if INTER_FETCHED.swap(true, Ordering::AcqRel) {
        return;
    }
    let urls = crate::text::full_faces::FILES
        .iter()
        .map(|file| super::platform::resolve_url(file, base))
        .collect();
    load(urls, true, false, window_key, move || wake());
}

/// Registers `(family, url)` for on-demand fetching on web without downloading at startup or
/// after frame 1. Fetches once when a shaped run references `family`, installs the decoded face
/// via `add_font`, advances `font_epoch()`, and wakes active windows.
pub fn register_lazy_font(family: &str, url: &str) {
    register_lazy_font_with(crate::text::LazyFont::for_family(family, url));
}

/// Registers a Unicode-range fallback font at `url` for on-demand fetching on web the first
/// time a shaped run contains an uncovered code point in `ranges` (as CSS `unicode-range` does).
pub fn register_lazy_font_for(url: &str, ranges: &[std::ops::RangeInclusive<u32>]) {
    crate::text::register_lazy_font_for(url, ranges.iter().cloned());
}

/// Registers a configured [`LazyFont`](crate::LazyFont) descriptor (family, URL, optional weight,
/// italic, and Unicode-range predicates) for on-demand fetching on web.
pub fn register_lazy_font_with(font: crate::text::LazyFont) {
    #[cfg(feature = "web-platform-text")]
    if super::page_fonts::register_lazy_as_css_font(&font) {
        return;
    }
    crate::text::register_lazy_font_with(font);
}

/// Installs the browser on-demand font fetcher hook once per page so `rune_text` dispatches
/// deduplicated `fetch()` calls whenever a shaped run matches a registered `LazyFont`.
pub(super) fn install_on_demand(
    share: bool,
    window_key: Option<String>,
    wake: impl Fn() + Send + Sync + 'static,
) {
    if ON_DEMAND_INSTALLED.swap(true, Ordering::AcqRel) {
        return;
    }
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
    crate::text::on_demand::set_fetcher(Arc::new(move |url: &str| {
        load_on_demand(url.to_owned(), share, window_key.clone(), Arc::clone(&wake));
    }));
}

fn load_on_demand(
    url: String,
    share: bool,
    window_key: Option<String>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    LATER.with_borrow_mut(|later| {
        if !later.seen.iter().any(|u| u == &url) {
            later.seen.push(url.clone());
        }
    });
    let bytes = super::platform::fetch_bytes(&url);
    rune_core::web_promise::spawn_local(async move {
        let decoded = match rune_core::web_promise::JsFuture::from(bytes).await {
            Ok(bytes) => super::page_fonts::decode_fetched_font_keep_wire(
                &url,
                js_sys::Uint8Array::new(&bytes).to_vec(),
                window_key.as_deref(),
            ),
            Err(e) => {
                web_sys::console::warn_2(&format!("rune: font {url} did not load:").into(), &e);
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Image,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::ImageFontLoadFailed,
                    window_key.as_deref(),
                    format!("font {url} did not load: {e:?}"),
                );
                None
            }
        };
        let Some(decoded) = decoded else {
            crate::text::on_demand::fail_load(&url);
            return;
        };
        if share {
            super::page_fonts::share_with_meta(decoded.wire_bytes(), &decoded.sfnt);
        }
        if crate::text::on_demand::complete_load(&url, decoded.into_sfnt()) {
            wake();
        }
    });
}

/// Arms post-Frame-1 font fetches once per page; `wake` runs as each set arrives. The full Inter
/// faces are fetched as one all-or-none batch only if cut-Inter demand latched during Frame 1 or
/// latches on a later frame / newly mounted island; the app's late fonts are fetched as another
/// set, each skipped alone if it fails.
/// `share` adds the late fonts to the page's own too (`page_fonts`).
pub(super) fn fetch(
    late: Vec<String>,
    share: bool,
    window_key: Option<String>,
    wake: impl Fn() + Send + Sync + 'static,
) {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
    #[cfg(all(feature = "embedded-sans", not(feature = "web-platform-text")))]
    {
        let base = MODULE_URL.with(String::clone);
        let fetch_key = window_key.clone();
        let fetch_wake = Arc::clone(&wake);
        crate::text::full_faces::set_embedded_inter_fetcher(Arc::new(move || {
            start_embedded_inter_fetch(&base, fetch_key.clone(), Arc::clone(&fetch_wake));
        }));
    }
    let later = LATER.with_borrow_mut(|later| {
        later.ready = Some((share, window_key.clone(), Arc::clone(&wake)));
        later.seen.extend_from_slice(&late);
        std::mem::take(&mut later.asked)
    });
    let mut late = late;
    late.extend(later);
    if !late.is_empty() {
        load(late, false, share, window_key, move || wake());
    }
}

/// [`now`]'s fonts, and, once the first frame is up, how [`fetch`] loads them.
#[derive(Default)]
struct Later {
    /// Asked for before the first frame: they go with the app's late fonts.
    asked: Vec<String>,
    /// Every URL asked for, so each loads once.
    seen: Vec<String>,
    ready: Option<(bool, Option<String>, Arc<dyn Fn() + Send + Sync>)>,
}

thread_local! {
    static LATER: RefCell<Later> = RefCell::default();
}

/// Fetches `url`'s font now, as `App::font_url_later`'s fonts are fetched: added to the app's
/// fonts when it arrives (every window takes it up on its next frame), reported and skipped if
/// it fails. Asked before the first frame, it waits for it. Each URL loads once.
pub(super) fn now(url: &str) {
    let ready = LATER.with_borrow_mut(|later| {
        if later.seen.iter().any(|u| u == url) {
            return None;
        }
        later.seen.push(url.to_owned());
        if later.ready.is_none() {
            later.asked.push(url.to_owned());
        }
        later.ready.clone()
    });
    if let Some((share, window_key, wake)) = ready {
        load(vec![url.to_owned()], false, share, window_key, move || wake());
    }
}
fn load(
    urls: Vec<String>,
    all_or_none: bool,
    share: bool,
    window_key: Option<String>,
    wake: impl Fn() + 'static,
) {
    let files: Vec<_> = urls.into_iter().map(|url| {
        let bytes = super::platform::fetch_bytes(&url);
        (url, bytes)
    }).collect();
    rune_core::web_promise::spawn_local(async move {
        if all_or_none {
            // Await all compressed responses first so a missing face aborts before any register.
            let mut raw_files = Vec::with_capacity(files.len());
            for (url, bytes) in files {
                match rune_core::web_promise::JsFuture::from(bytes).await {
                    Ok(bytes) => raw_files.push((url, js_sys::Uint8Array::new(&bytes).to_vec())),
                    Err(e) => {
                        let note = format!("rune: {url} did not load, so text outside Latin, Greek and Cyrillic draws in fallback fonts:");
                        web_sys::console::warn_2(&note.into(), &e);
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Image,
                            rune_core::diagnostic::DiagnosticSeverity::Degraded,
                            rune_core::diagnostic::DiagnosticCode::ImageFontLoadFailed,
                            window_key.as_deref(),
                            format!("{url} did not load, so text outside Latin, Greek and Cyrillic draws in fallback fonts: {e:?}"),
                        );
                        return;
                    }
                }
            }
            let mut faces = Vec::with_capacity(raw_files.len());
            for (url, raw) in raw_files {
                let Some(decoded) =
                    super::page_fonts::decode_fetched_font_keep_wire(&url, raw, window_key.as_deref())
                else {
                    return;
                };
                if share {
                    super::page_fonts::share_with_meta(decoded.wire_bytes(), &decoded.sfnt);
                }
                faces.push(decoded.into_sfnt());
            }
            if faces.is_empty() {
                return;
            }
            crate::text::full_faces::arrive(faces);
            wake();
            return;
        }
        // Late / on-demand batch: decode, share compact WOFF2, and register each font one at a
        // time so every temporary uncompressed buffer drops before the next WOFF2 decodes.
        for (url, bytes) in files {
            match rune_core::web_promise::JsFuture::from(bytes).await {
                Ok(bytes) => {
                    let Some(decoded) = super::page_fonts::decode_fetched_font_keep_wire(
                        &url,
                        js_sys::Uint8Array::new(&bytes).to_vec(),
                        window_key.as_deref(),
                    ) else {
                        continue;
                    };
                    if share || cfg!(feature = "web-platform-text") {
                        super::page_fonts::share_with_meta(decoded.wire_bytes(), &decoded.sfnt);
                    }
                    if !cfg!(feature = "web-platform-text") {
                        let (_, added) = crate::text::full_faces::arrive_one(decoded.into_sfnt());
                        if added {
                            wake();
                        }
                    }
                }
                Err(e) => {
                    web_sys::console::warn_2(&format!("rune: font {url} did not load:").into(), &e);
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Image,
                        rune_core::diagnostic::DiagnosticSeverity::Degraded,
                        rune_core::diagnostic::DiagnosticCode::ImageFontLoadFailed,
                        window_key.as_deref(),
                        format!("font {url} did not load: {e:?}"),
                    );
                }
            }
        }
    });
}
