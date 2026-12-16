use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/src/platform/web/platform.js")]
extern "C" {
    #[wasm_bindgen(js_name = writeClipboard)]
    pub(crate) fn write_clipboard(text: &str, html: &str, png: &[u8]) -> js_sys::Promise;
    #[wasm_bindgen(js_name = writeClipboardImage)]
    pub(crate) fn write_clipboard_image(extract: &js_sys::Function, check_outcome: &js_sys::Function, max_bytes: u32) -> js_sys::Promise;
    #[wasm_bindgen(js_name = readClipboard)]
    pub(crate) fn read_clipboard(rich: bool, image: bool, max_image: u32) -> js_sys::Promise;
    #[wasm_bindgen(catch, js_name = openLink)]
    pub(crate) fn open_link(url: &str) -> Result<bool, JsValue>;
    /// `[absolute href, on this page's origin]`.
    #[wasm_bindgen(catch, js_name = resolveLink)]
    pub(crate) fn resolve_link(url: &str) -> Result<js_sys::Array, JsValue>;
    #[wasm_bindgen(catch, js_name = assignLink)]
    pub(crate) fn assign_link(href: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = currentUrl)]
    pub(crate) fn current_url() -> String;
    #[wasm_bindgen(catch, js_name = pushUrl)]
    pub(crate) fn push_url(url: &str) -> Result<String, JsValue>;
    #[wasm_bindgen(catch, js_name = replaceUrl)]
    pub(crate) fn replace_url(url: &str) -> Result<String, JsValue>;
    #[wasm_bindgen(js_name = syncLocation)]
    pub(crate) fn sync_location() -> String;
    #[wasm_bindgen(js_name = watchLocation)]
    pub(crate) fn watch_location(callback: &js_sys::Function) -> js_sys::Function;
    /// Resolves to the `Uint8Array` body of `url`, relative to the page.
    #[wasm_bindgen(js_name = fetchBytes)]
    pub(crate) fn fetch_bytes(url: &str) -> js_sys::Promise;
    /// `url` resolved against `base`.
    #[wasm_bindgen(js_name = resolveUrl)]
    pub(crate) fn resolve_url(url: &str, base: &str) -> String;
    #[wasm_bindgen(js_name = objectUrl)]
    pub(crate) fn object_url(bytes: &[u8], kind: &str) -> String;
    #[wasm_bindgen(js_name = revokeUrl)]
    pub(crate) fn revoke_url(url: &str);
    /// Sets the canvas's CSS `cursor`, or clears it when `css` is empty.
    #[wasm_bindgen(js_name = setCursor)]
    pub(crate) fn set_cursor(canvas: &web_sys::HtmlCanvasElement, css: &str);
    /// Styles an inline `App::canvas_id` canvas to its parent's width and (when `fit_height` is
    /// false and CSS gave the canvas no height) `spec_height` from `AppSpec::size`.
    #[wasm_bindgen(js_name = styleInlineCanvas)]
    pub(super) fn style_inline_canvas(canvas: &web_sys::HtmlCanvasElement, spec_height: f32, fit_height: bool);
    #[wasm_bindgen(js_name = nextIdle)]
    pub(crate) fn next_idle(timeout: u32) -> js_sys::Promise;
    #[wasm_bindgen(js_name = scheduleIdleTask)]
    pub(super) fn schedule_idle_task(callback: &js_sys::Function, timeout_ms: u32, fallback_ms: u32) -> js_sys::Function;
    #[wasm_bindgen(js_name = disposeAllIdleTasks)]
    pub(super) fn dispose_all_idle_tasks();
    #[wasm_bindgen(js_name = watchDocumentFonts)]
    pub(crate) fn watch_document_fonts(callback: &js_sys::Function) -> js_sys::Function;
    #[wasm_bindgen(js_name = visualViewportScale)]
    pub(super) fn visual_viewport_scale() -> f32;
    pub(super) fn viewport(canvas: &web_sys::HtmlCanvasElement, callback: &js_sys::Function, embedded: bool) -> js_sys::Function;
    #[wasm_bindgen(js_name = disposeAllViewports)]
    pub(super) fn dispose_all_viewports();
    #[wasm_bindgen(js_name = disposeAllClipboardWrites)]
    pub(super) fn dispose_all_clipboard_writes();
    #[wasm_bindgen(js_name = installPageLifecycle)]
    pub(super) fn install_page_lifecycle(on_page_hide: &js_sys::Function, on_page_show: &js_sys::Function) -> JsValue;
    #[wasm_bindgen(js_name = setConfirmLeave)]
    pub(super) fn set_confirm_leave(handle: &JsValue, enabled: bool);
    #[wasm_bindgen(js_name = disposePageLifecycle)]
    pub(super) fn dispose_page_lifecycle(handle: &JsValue);
    #[wasm_bindgen(js_name = preferredLanguages)]
    pub(crate) fn preferred_languages() -> js_sys::Array;
    #[wasm_bindgen(js_name = systemHourCycle)]
    pub(crate) fn system_hour_cycle() -> String;
    #[wasm_bindgen(catch, js_name = printPdf)]
    pub(crate) fn print_pdf(bytes: &[u8], title: &str) -> Result<bool, JsValue>;
    #[wasm_bindgen(catch, js_name = printHtml)]
    pub(crate) fn print_html(html: &str) -> Result<bool, JsValue>;
    #[wasm_bindgen(catch, js_name = printRgbaPages)]
    pub(crate) fn print_rgba_pages(dims: &js_sys::Uint32Array, buffers: &js_sys::Array, css: &str, title: &str) -> Result<bool, JsValue>;
    #[wasm_bindgen(catch, js_name = writeStaticSnapshot)]
    pub(crate) fn write_static_snapshot(key: &str, value: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = readStaticSnapshot)]
    pub(crate) fn read_static_snapshot(key: &str) -> Option<String>;
    #[wasm_bindgen(js_name = clearStaticSnapshot)]
    pub(crate) fn clear_static_snapshot(key: &str);
}
