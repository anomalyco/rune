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
    #[wasm_bindgen(js_name = screenWorkArea)]
    pub(super) fn screen_work_area() -> Option<js_sys::Array>;
    #[wasm_bindgen(js_name = openPopupWindow)]
    pub(super) fn open_popup_window(
        title: &str,
        features: &str,
        open_inactive: bool,
        on_close: &js_sys::Function,
    ) -> JsValue;
    #[wasm_bindgen(js_name = popupError)]
    pub(super) fn popup_error(handle: &JsValue) -> Option<String>;
    #[wasm_bindgen(js_name = popupCanvas)]
    pub(super) fn popup_canvas(handle: &JsValue) -> JsValue;
    #[wasm_bindgen(js_name = isPopupClosed)]
    pub(super) fn is_popup_closed(handle: &JsValue) -> bool;
    #[wasm_bindgen(js_name = focusPopup)]
    pub(super) fn focus_popup(handle: &JsValue);
    #[wasm_bindgen(js_name = movePopup)]
    pub(super) fn move_popup(handle: &JsValue, x: f64, y: f64);
    #[wasm_bindgen(js_name = resizePopup)]
    pub(super) fn resize_popup(handle: &JsValue, width: f64, height: f64);
    #[wasm_bindgen(js_name = popupBounds)]
    pub(super) fn popup_bounds(handle: &JsValue) -> Option<js_sys::Array>;
    #[wasm_bindgen(js_name = closePopup)]
    pub(super) fn close_popup(handle: &JsValue);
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
    #[wasm_bindgen(js_name = historyBack)]
    pub(crate) fn history_back();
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
    /// Detaches inline-canvas fallback height watchers and removes any Rune-applied fallback height.
    #[wasm_bindgen(js_name = clearInlineCanvasStyle)]
    pub(super) fn clear_inline_canvas_style(canvas: &web_sys::HtmlCanvasElement);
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

#[wasm_bindgen(module = "/src/platform/web/bridge.js")]
extern "C" {
    #[wasm_bindgen(js_name = claimWebFile)]
    fn claim_web_file(id: u32) -> bool;
    #[wasm_bindgen(js_name = webFile)]
    fn web_file(id: u32) -> JsValue;
    #[wasm_bindgen(js_name = releaseWebFile)]
    fn release_web_file(id: u32);
    #[wasm_bindgen(js_name = readWebFile)]
    fn read_web_file(id: u32, max: u32) -> js_sys::Promise;

    #[wasm_bindgen(js_name = claimPickedFile)]
    pub(super) fn claim_picked_file(id: u32) -> bool;
    #[wasm_bindgen(js_name = pickedFile)]
    fn picked_file(id: u32) -> JsValue;
    #[wasm_bindgen(js_name = releasePickedFile)]
    fn release_picked_file(id: u32);
    #[wasm_bindgen(js_name = readPickedFile)]
    fn read_picked_file(id: u32) -> js_sys::Promise;
    #[wasm_bindgen(js_name = readPickedFileRange)]
    fn read_picked_file_range(id: u32, start: f64, end: f64) -> js_sys::Promise;
    #[wasm_bindgen(js_name = writePickedFile)]
    fn write_picked_file(id: u32, bytes: &js_sys::Uint8Array) -> js_sys::Promise;

    #[wasm_bindgen(js_name = attachNativeView)]
    pub(super) fn attach_native_view(
        handle: &JsValue,
        id: &str,
        clip_el: &JsValue,
        container_el: &JsValue,
        under: bool,
    );
    #[wasm_bindgen(js_name = syncNativeViews)]
    pub(super) fn sync_native_views(
        handle: &JsValue,
        scale: f64,
        prune: bool,
        updates: &[f64],
        clip_paths: &str,
        shield_changed: bool,
        shield_clip_path: &str,
    );
    #[wasm_bindgen(js_name = focusNativeView)]
    pub(super) fn focus_native_view(handle: &JsValue, json: &str);
    #[wasm_bindgen(js_name = hasNativeViewFocus)]
    pub(super) fn has_native_view_focus(handle: &JsValue) -> bool;
    #[wasm_bindgen(js_name = detachNativeViews)]
    pub(super) fn detach_native_views(handle: &JsValue);
    #[wasm_bindgen(js_name = detachNativeViewsForCanvas)]
    pub(super) fn detach_native_views_for_canvas(canvas: &JsValue);
}

/// Registers the `bridge.js` clipboard file callbacks in `rune-transfer`.
pub(super) fn register_web_file_ops() {
    rune_transfer::clipboard::web_file::register_ops(rune_transfer::clipboard::web_file::WebFileOps {
        claim_web_file,
        web_file,
        release_web_file,
        read_web_file,
    });
}

/// Registers the `bridge.js` picked/dropped file-handle callbacks in `rune-transfer`.
pub(super) fn register_file_handle_ops() {
    rune_transfer::file_handle::register_web_ops(rune_transfer::file_handle::FileHandleWebOps {
        picked_file,
        release_picked_file,
        read_picked_file,
        read_picked_file_range,
        write_picked_file,
    });
}
