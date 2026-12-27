//! Narrow `OnceLock` callback slots registered by `rune` so `rune-el` stays strictly free of
//! `rune-window`, `rune-render`, `rune-gpu`, platform probes, and host runtime state.

#![forbid(unsafe_code)]

use std::panic::Location;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use rune_core::HourCycle;
use rune_core::system_prefs::SystemScrollBars;

use crate::app_drag::ActiveAppDragInfo;

#[derive(Clone, Copy)]
pub struct PerfWarnHooks {
    pub live_text_ignored: fn(Option<&Location<'_>>, &str),
    pub text_wrap_ignored: fn(&str, &Location<'_>),
    #[cfg(debug_assertions)]
    pub text_align_ignored: fn(&str, &Location<'_>),
    pub virtual_rows_append_broken: fn(&str, Option<&Location<'_>>, usize, &str, &str),
    pub reveal_selected_on_virtual_rows: fn(&str, Option<&Location<'_>>),
    pub memo_key_replaced: fn(&str, &str, &Location<'_>),
    pub memo_id_reused: fn(&str, &Location<'_>),
}

#[derive(Clone, Copy)]
pub struct AppDragHooks {
    pub is_globally_active: fn() -> bool,
    pub active_info_at: fn(Option<[f32; 2]>) -> Option<ActiveAppDragInfo>,
}

#[derive(Clone, Copy)]
pub struct PlatformHooks {
    pub cached_languages: fn() -> &'static [String],
    pub cached_hour_cycle: fn() -> HourCycle,
    pub scoped_scroll_bars: fn() -> Option<SystemScrollBars>,
    pub offscreen_dialogs_suppressed: fn() -> bool,
    pub waker: fn(&'static Location<'static>, Duration),
    pub clipboard_hook_registered: fn() -> bool,
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
pub struct WebHooks {
    pub safe_area: fn() -> [f32; 4],
    pub hover_none: fn() -> bool,
    pub touch_controls: fn() -> bool,
}

#[derive(Clone, Copy)]
pub struct TextHooks {
    pub primary_extents: fn(rune_core::tok::TextStyle) -> Option<(f32, f32)>,
    pub add_font_checked: fn(std::sync::Arc<[u8]>) -> (Vec<String>, bool),
    pub add_font_with_checked: fn(std::sync::Arc<[u8]>, crate::text::FontFace) -> (Vec<String>, bool),
    pub add_static_font_checked: fn(&'static [u8]) -> (Vec<String>, bool),
    pub add_static_font_with_checked: fn(&'static [u8], crate::text::FontFace) -> (Vec<String>, bool),
}

static TEXT: OnceLock<TextHooks> = OnceLock::new();

pub fn register_text(hooks: TextHooks) {
    TEXT.set(hooks).ok();
}

#[inline]
pub fn primary_extents(style: rune_core::tok::TextStyle) -> Option<(f32, f32)> {
    TEXT.get().and_then(|h| (h.primary_extents)(style))
}

#[inline]
pub fn add_font_checked(bytes: std::sync::Arc<[u8]>) -> (Vec<String>, bool) {
    TEXT.get().map_or_else(|| (Vec::new(), false), |h| (h.add_font_checked)(bytes))
}

#[inline]
pub fn add_font_with_checked(bytes: std::sync::Arc<[u8]>, face: crate::text::FontFace) -> (Vec<String>, bool) {
    TEXT.get().map_or_else(|| (Vec::new(), false), |h| (h.add_font_with_checked)(bytes, face))
}

#[inline]
pub fn add_static_font_checked(bytes: &'static [u8]) -> (Vec<String>, bool) {
    TEXT.get().map_or_else(|| (Vec::new(), false), |h| (h.add_static_font_checked)(bytes))
}

#[inline]
pub fn add_static_font_with_checked(bytes: &'static [u8], face: crate::text::FontFace) -> (Vec<String>, bool) {
    TEXT.get().map_or_else(|| (Vec::new(), false), |h| (h.add_static_font_with_checked)(bytes, face))
}

static PERF_WARN: OnceLock<PerfWarnHooks> = OnceLock::new();
static APP_DRAG: OnceLock<AppDragHooks> = OnceLock::new();
static PLATFORM: OnceLock<PlatformHooks> = OnceLock::new();
#[cfg(target_arch = "wasm32")]
static WEB: OnceLock<WebHooks> = OnceLock::new();
static WRITE_PNG: OnceLock<fn(&Path, u32, u32, &[u8]) -> std::io::Result<()>> = OnceLock::new();

pub fn register_perf_warn(hooks: PerfWarnHooks) { PERF_WARN.get_or_init(|| hooks); }
pub fn register_app_drag(hooks: AppDragHooks) { APP_DRAG.get_or_init(|| hooks); }
pub fn register_platform(hooks: PlatformHooks) { PLATFORM.get_or_init(|| hooks); }
#[cfg(target_arch = "wasm32")]
pub fn register_web(hooks: WebHooks) { WEB.get_or_init(|| hooks); }
pub fn register_write_png(hook: fn(&Path, u32, u32, &[u8]) -> std::io::Result<()>) { WRITE_PNG.get_or_init(|| hook); }

#[inline]
pub fn live_text_ignored(site: Option<&Location<'_>>, reason: &str) {
    if let Some(h) = PERF_WARN.get() { (h.live_text_ignored)(site, reason); }
}

#[inline]
pub fn text_wrap_ignored(method: &str, site: &Location<'_>) {
    if let Some(h) = PERF_WARN.get() { (h.text_wrap_ignored)(method, site); }
}

#[cfg(debug_assertions)]
#[inline]
pub fn text_align_ignored(method: &str, site: &Location<'_>) {
    if let Some(h) = PERF_WARN.get() { (h.text_align_ignored)(method, site); }
}

#[inline]
pub fn virtual_rows_append_broken(path: &str, site: Option<&Location<'_>>, index: usize, expected: &str, actual: &str) {
    if let Some(h) = PERF_WARN.get() { (h.virtual_rows_append_broken)(path, site, index, expected, actual); }
}

#[inline]
pub fn reveal_selected_on_virtual_rows(path: &str, site: Option<&Location<'_>>) {
    if let Some(h) = PERF_WARN.get() { (h.reveal_selected_on_virtual_rows)(path, site); }
}

#[inline]
pub fn app_drag_active() -> bool {
    APP_DRAG.get().is_some_and(|h| (h.is_globally_active)())
}

#[inline]
pub fn app_drag_info_at(pointer: Option<[f32; 2]>) -> Option<ActiveAppDragInfo> {
    APP_DRAG.get().and_then(|h| (h.active_info_at)(pointer))
}

#[inline]
pub fn cached_languages() -> &'static [String] {
    PLATFORM.get().map_or(&[], |h| (h.cached_languages)())
}

#[inline]
pub fn cached_hour_cycle() -> HourCycle {
    PLATFORM.get().map_or(HourCycle::H24, |h| (h.cached_hour_cycle)())
}

#[inline]
pub fn scoped_scroll_bars() -> Option<SystemScrollBars> {
    PLATFORM.get().and_then(|h| (h.scoped_scroll_bars)())
}

#[inline]
pub fn offscreen_dialogs_suppressed() -> bool {
    PLATFORM.get().is_some_and(|h| (h.offscreen_dialogs_suppressed)())
}

#[inline]
pub fn waker(at: &'static Location<'static>, wait: Duration) {
    if let Some(h) = PLATFORM.get() { (h.waker)(at, wait); }
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn web_safe_area() -> [f32; 4] {
    WEB.get().map_or([0.0; 4], |h| (h.safe_area)())
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn web_hover_none() -> bool {
    WEB.get().is_some_and(|h| (h.hover_none)())
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub fn web_touch_controls() -> bool {
    WEB.get().is_some_and(|h| (h.touch_controls)())
}

pub fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
    if let Some(h) = WRITE_PNG.get() {
        return h(path, width, height, rgba);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes = rune_transfer::drag_out::encode_png(width, height, rgba)
        .ok_or_else(|| std::io::Error::other("invalid PNG dimensions or RGBA buffer length"))?;
    std::fs::write(path, bytes)
}

#[inline]
pub fn memo_key_replaced(id: &str, existing: &str, site: &Location<'_>) {
    if let Some(h) = PERF_WARN.get() { (h.memo_key_replaced)(id, existing, site); }
}

#[inline]
pub fn memo_id_reused(id: &str, site: &Location<'_>) {
    if let Some(h) = PERF_WARN.get() { (h.memo_id_reused)(id, site); }
}

#[inline]
pub fn clipboard_hook_registered() -> bool {
    crate::el::used::clipboard_used() || PLATFORM.get().is_some_and(|h| (h.clipboard_hook_registered)())
}

static SHORTCUT_LABEL: OnceLock<fn(&crate::Shortcut, &str) -> Option<String>> = OnceLock::new();
static KEYBOARD_LAYOUT_GENERATION: OnceLock<fn() -> u64> = OnceLock::new();

pub fn register_shortcut_label(hook: fn(&crate::Shortcut, &str) -> Option<String>) {
    SHORTCUT_LABEL.get_or_init(|| hook);
}

#[inline]
pub fn shortcut_label(shortcut: &crate::Shortcut, name: &str) -> Option<String> {
    SHORTCUT_LABEL.get().and_then(|h| h(shortcut, name))
}

pub fn register_keyboard_layout_generation(hook: fn() -> u64) {
    KEYBOARD_LAYOUT_GENERATION.get_or_init(|| hook);
}

#[inline]
pub fn keyboard_layout_generation() -> u64 {
    KEYBOARD_LAYOUT_GENERATION.get().map_or(0, |h| h())
}

static FOCUS_CLAIMS_MENU_KEYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Records whether the currently focused window's focused element opted into
/// [`crate::El::claims_menu_keys`], read synchronously by native menu-equivalent dispatch.
#[inline]
pub fn set_focus_claims_menu_keys(claims: bool) {
    FOCUS_CLAIMS_MENU_KEYS.store(claims, std::sync::atomic::Ordering::Relaxed);
}

/// Returns whether the focused window's focused element opted into [`crate::El::claims_menu_keys`].
#[inline]
pub fn focus_claims_menu_keys() -> bool {
    FOCUS_CLAIMS_MENU_KEYS.load(std::sync::atomic::Ordering::Relaxed)
}
