//! Native `wasm32` Web windowing backend for Rune.
//!
//! Implements [`PlatformEventLoop`](crate::backend::PlatformEventLoop),
//! [`PlatformActiveLoop`](crate::backend::PlatformActiveLoop),
//! [`PlatformEventLoopProxy`](crate::backend::PlatformEventLoopProxy), and
//! [`PlatformWindow`](crate::backend::PlatformWindow) directly over `web-sys` with
//! `requestAnimationFrame`, `setTimeout`, and `queueMicrotask` scheduling and zero
//! `RefCell`-borrowing panic teardown via [`detach_all_web_listeners`].

mod canvas;
mod cursor;
mod detach;
mod event_loop;
mod input;
mod keyboard;
mod observers;
mod schedule;
mod window;

use std::sync::OnceLock;

use js_sys::Array;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::wasm_bindgen;
use web_sys::{Document, Navigator, VisibilityState, Window};

pub use crate::platform::web::WebWindowAttributes;
pub use detach::detach_all_web_listeners;
pub use event_loop::{WebActiveLoop, WebEventLoop, WebProxy};
pub use window::WebWindow;

/// Returns a finite, positive `window.devicePixelRatio` (falling back to `1.0`).
#[inline]
pub(crate) fn scale_factor(window: &Window) -> f64 {
    let dpr = window.device_pixel_ratio();
    if dpr.is_finite() && dpr > 0.0 { dpr } else { 1.0 }
}

/// Returns `true` when `document.visibilityState === "visible"`.
#[inline]
pub(crate) fn is_visible(document: &Document) -> bool {
    document.visibility_state() == VisibilityState::Visible
}

/// Queries `(prefers-color-scheme: dark)` on `window`.
pub(crate) fn is_dark_mode(window: &Window) -> Option<bool> {
    window
        .match_media("(prefers-color-scheme: dark)")
        .ok()
        .flatten()
        .map(|mql| mql.matches())
}

/// Rendering engine detected once from `navigator.userAgentData` / `navigator.userAgent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserEngine {
    Chromium,
    Gecko,
    WebKit,
}

/// Detects the browser layout engine once for `movementX/Y` coalesced-event quirks.
pub(crate) fn browser_engine(window: &Window) -> Option<BrowserEngine> {
    static ENGINE: OnceLock<Option<BrowserEngine>> = OnceLock::new();

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(extends = Navigator)]
        type NavigatorExt;

        #[wasm_bindgen(method, getter, js_name = userAgentData)]
        fn user_agent_data(this: &NavigatorExt) -> Option<NavigatorUaData>;

        type NavigatorUaData;

        #[wasm_bindgen(method, getter)]
        fn brands(this: &NavigatorUaData) -> Array;

        type NavigatorUaBrandVersion;

        #[wasm_bindgen(method, getter)]
        fn brand(this: &NavigatorUaBrandVersion) -> String;
    }

    *ENGINE.get_or_init(|| {
        let nav: NavigatorExt = window.navigator().unchecked_into();
        if let Some(data) = nav.user_agent_data() {
            for item in data.brands().iter() {
                let brand = item.unchecked_into::<NavigatorUaBrandVersion>().brand();
                match brand.as_str() {
                    "Chromium" => return Some(BrowserEngine::Chromium),
                    "Gecko" => return Some(BrowserEngine::Gecko),
                    "WebKit" => return Some(BrowserEngine::WebKit),
                    _ => {}
                }
            }
            return None;
        }
        let ua = nav.user_agent().ok()?;
        if ua.contains("Chrome/") {
            Some(BrowserEngine::Chromium)
        } else if ua.contains("Gecko/") {
            Some(BrowserEngine::Gecko)
        } else if ua.contains("AppleWebKit/") {
            Some(BrowserEngine::WebKit)
        } else {
            None
        }
    })
}