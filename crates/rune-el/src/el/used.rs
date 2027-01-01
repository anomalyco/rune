//! Monotonic `AtomicBool` latches set by `El` and `Tx` builders when an optional subsystem is
//! constructed, so `el` never references `runtime::hooks`, `clipboard`, `drag_out`, or
//! `runtime::web_export` directly.
//!
//! Each subsystem's lazy reader checks its `OnceLock` hook slot first and, when unset while its
//! `USED_*` latch is `true`, calls its `#[cold]` registration function once. When an app never
//! constructs a subsystem, Thin LTO folds its latch to `false` and dead-strips the cold
//! initializer and hooked subsystem without feature flags.

use std::sync::atomic::{AtomicBool, Ordering};

/// Set by editable-field constructors and edit/IME `El` builders.
#[cfg(feature = "text-edit")]
#[doc(hidden)] pub static USED_EDIT: AtomicBool = AtomicBool::new(false);
/// Set by `grid()` and `GridRow` builders.
#[doc(hidden)] pub static USED_GRID: AtomicBool = AtomicBool::new(false);
/// Set by `icon()`, `El::help` with icon, and inline/pill icon builders.
#[doc(hidden)] pub static USED_ICON: AtomicBool = AtomicBool::new(false);
/// Set by selectable-text, link, selection-menu, and `Tx` selection/primary-selection builders,
/// and by direct `runtime::hooks::register_selection()` calls outside `el`.
#[doc(hidden)] pub static USED_SELECTION: AtomicBool = AtomicBool::new(false);
/// Set by `ElementShader::new`, `El::shader`, and `Tx::prewarm_shader*`.
#[doc(hidden)] pub static USED_SHADER: AtomicBool = AtomicBool::new(false);
/// Set by `ShapeBuilder`, `El::shape`, `GridRow::shape`, and rotation/sequence `El` builders.
#[doc(hidden)] pub static USED_VECTOR: AtomicBool = AtomicBool::new(false);
/// Set by `El::native_surface` (and `El::video`).
#[cfg(feature = "media")]
#[doc(hidden)] pub static USED_VIDEO: AtomicBool = AtomicBool::new(false);
/// Set by `El::virtual_rows` and `El::virtualize` / `items`.
#[doc(hidden)] pub static USED_VIRTUAL: AtomicBool = AtomicBool::new(false);
/// Set by clipboard `El`/`Tx` builders (`El::on_paste*`, `El::selectable`, `Tx::copy*`, etc.).
#[doc(hidden)] pub static USED_CLIPBOARD: AtomicBool = AtomicBool::new(false);
/// Set by `El::drag_out`, `Tx::handoff_drag_out`, and editable pill drag-out builders.
#[doc(hidden)] pub static USED_DRAG_OUT: AtomicBool = AtomicBool::new(false);
/// Set by `DropSpec::default` on macOS so ImageIO TIFF-to-PNG transcoding stays lazy.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub static USED_TIFF_TO_PNG: AtomicBool = AtomicBool::new(false);
/// Set by `Tx::snapshot_static_html` and `Tx::snapshot_static_html_erased`.
#[cfg(any(feature = "static-html-snapshot", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub static USED_STATIC_HTML_SNAPSHOT: AtomicBool = AtomicBool::new(false);
/// Set by file-dialog, photo-picker, and `FileDialogs` builders.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub static USED_FILE_DIALOG: AtomicBool = AtomicBool::new(false);
/// Set by `PopupMenu` and `Tx::popup_menu*` / `Tx::resolve_popup_menu` builders.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub static USED_POPUP_MENU: AtomicBool = AtomicBool::new(false);
/// Set by `Share` and `Tx::share` builders.
#[doc(hidden)] pub static USED_SHARE: AtomicBool = AtomicBool::new(false);
/// Set by `AuthSessionOptions` and `Tx::open_auth*` builders.
#[doc(hidden)] pub static USED_AUTH_SESSION: AtomicBool = AtomicBool::new(false);
/// Set by `UserPresenceOptions` and `Tx::request_user_presence` builders.
#[doc(hidden)] pub static USED_USER_PRESENCE: AtomicBool = AtomicBool::new(false);
/// Set by `PaymentRequest` and `Tx::pay` builders.
#[doc(hidden)] pub static USED_PAYMENT: AtomicBool = AtomicBool::new(false);
/// Set by `El::native_view`, `El::native_view_under`, and `NativeView` hosting builders.
#[doc(hidden)] pub static USED_NATIVE_VIEW: AtomicBool = AtomicBool::new(false);
/// Set by `DragPayload::new` (and `DragPayload::tagged`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub static USED_APP_DRAG: AtomicBool = AtomicBool::new(false);
/// Set by `El::text_gradient` and `El::set_text_gradient` for non-empty text gradients.
#[doc(hidden)] pub static USED_TEXT_GRADIENT: AtomicBool = AtomicBool::new(false);
/// Set by `Tx::capture_subtree`, `Tx::capture_subtree_with`, `Tx::capture_subtree_erased`,
/// `Tx::capture_subtree_with_erased`, `CpuPainter::capture_subtree`,
/// `Renderer::capture_subtree_pixels`, and `Runtime::capture_subtree_pixels`.
#[doc(hidden)] pub static USED_SUBTREE_CAPTURE: AtomicBool = AtomicBool::new(false);
/// Set by `RetainedRegion::new` and `RetainedRegion::make_spec` (and synchronized on `hot`
/// builds when expanding an element carrying `ElFlags::HAS_RETAINED`).
static USED_RETAINED_REGION: AtomicBool = AtomicBool::new(false);
/// Set by `Tx::read_elements` and `Tx::read_elements_erased`.
#[doc(hidden)] pub static USED_ELEMENTS_READ: AtomicBool = AtomicBool::new(false);
/// Set by `Tx::capture_frame*` and `CaptureQueue::enqueue_raw`.
#[doc(hidden)] pub static USED_FRAME_CAPTURE: AtomicBool = AtomicBool::new(false);
/// Set by `El::set_virtual_grid` (`El::virtual_grid*` and `El::virtual_grid_sections*`).
#[doc(hidden)] pub static USED_VIRTUAL_GRID: AtomicBool = AtomicBool::new(false);

/// Marks the text-editing subsystem used and preserves immediate `LAYER_EFFECTS_HOOK`
/// registration (matching `register_edit_cold`).
#[inline(always)]
#[doc(hidden)] pub fn mark_edit() {
    #[cfg(feature = "text-edit")]
    {
        USED_EDIT.store(true, Ordering::Relaxed);
        rune_core::render_used::mark_layer_isolation();
    }
}

/// Marks the terminal grid subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_grid() {
    USED_GRID.store(true, Ordering::Relaxed);
}

/// Marks the SVG icon subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_icon() {
    USED_ICON.store(true, Ordering::Relaxed);
}

/// Marks the text-selection subsystem used and preserves immediate `LAYER_EFFECTS_HOOK`
/// registration (matching `register_selection_cold`).
#[inline(always)]
#[doc(hidden)] pub fn mark_selection() {
    USED_SELECTION.store(true, Ordering::Relaxed);
    rune_core::render_used::mark_layer_isolation();
}

/// Marks the custom element-shader subsystem and the lazy runtime WGSL compiler latch used
/// (matching `register_shader_cold` and `rune_gpu::register_metal_wgsl_compiler`'s contract).
#[inline(always)]
#[doc(hidden)] pub fn mark_shader() {
    USED_SHADER.store(true, Ordering::Relaxed);
    rune_core::render_used::mark_wgsl_compiler();
}

/// Marks the vector/shape/Lottie subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_vector() {
    USED_VECTOR.store(true, Ordering::Relaxed);
}

/// Marks the video/native-surface subsystem used.
#[cfg(feature = "media")]
#[inline(always)]
#[doc(hidden)] pub fn mark_video() {
    USED_VIDEO.store(true, Ordering::Relaxed);
}

/// Marks the virtual-list/items subsystem used and preserves immediate `LAYER_EFFECTS_HOOK`
/// registration (matching `register_virtual_cold`).
#[inline(always)]
#[doc(hidden)] pub fn mark_virtual() {
    USED_VIRTUAL.store(true, Ordering::Relaxed);
    rune_core::render_used::mark_layer_isolation();
}

/// Marks the clipboard subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_clipboard() {
    USED_CLIPBOARD.store(true, Ordering::Relaxed);
}

/// Marks the OS drag-out subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_drag_out() {
    USED_DRAG_OUT.store(true, Ordering::Relaxed);
}

/// Marks the macOS TIFF-to-PNG transcoder hook used.
#[cfg(target_os = "macos")]
#[inline(always)]
#[doc(hidden)] pub fn mark_tiff_to_png() {
    USED_TIFF_TO_PNG.store(true, Ordering::Relaxed);
}

/// Marks the static-HTML snapshot subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_static_html_snapshot() {
    #[cfg(any(feature = "static-html-snapshot", any(test, feature = "test-helpers")))]
    USED_STATIC_HTML_SNAPSHOT.store(true, Ordering::Relaxed);
}

/// Marks the file-dialog subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_file_dialog() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    USED_FILE_DIALOG.store(true, Ordering::Relaxed);
}

/// Marks the popup-menu subsystem used and preserves immediate `LAYER_EFFECTS_HOOK`
/// registration (matching `register_popup_menu_cold`).
#[inline(always)]
#[doc(hidden)] pub fn mark_popup_menu() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        USED_POPUP_MENU.store(true, Ordering::Relaxed);
        rune_core::render_used::mark_layer_isolation();
    }
}

/// Marks the share-sheet subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_share() {
    USED_SHARE.store(true, Ordering::Relaxed);
}

/// Marks the in-app authentication session subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_auth_session() {
    USED_AUTH_SESSION.store(true, Ordering::Relaxed);
}

/// Marks the user-presence subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_user_presence() {
    USED_USER_PRESENCE.store(true, Ordering::Relaxed);
}

/// Marks the payment-sheet subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_payment() {
    USED_PAYMENT.store(true, Ordering::Relaxed);
}

/// Marks the native-view hosting subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_native_view() {
    USED_NATIVE_VIEW.store(true, Ordering::Relaxed);
}

/// Marks the in-app drag subsystem used.
#[inline(always)]
#[doc(hidden)] pub fn mark_app_drag() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    USED_APP_DRAG.store(true, Ordering::Relaxed);
}

/// Marks per-glyph linear text-gradient shading used.
#[inline(always)]
#[doc(hidden)] pub fn mark_text_gradient() {
    USED_TEXT_GRADIENT.store(true, Ordering::Release);
}

/// Marks isolated element-subtree capture and readback used.
#[inline(always)]
#[doc(hidden)] pub fn mark_subtree_capture() {
    USED_SUBTREE_CAPTURE.store(true, Ordering::Release);
}

/// Marks the `RetainedRegion` subsystem used and preserves immediate `LAYER_EFFECTS_HOOK`
/// registration (matching `RetainedRegion::new`).
#[inline(always)]
#[doc(hidden)] pub fn mark_retained_region() {
    USED_RETAINED_REGION.store(true, Ordering::Release);
    rune_core::render_used::mark_layer_isolation();
}

/// Marks deferred presented-element inspection (`Tx::read_elements*`) used.
#[inline(always)]
#[doc(hidden)] pub fn mark_elements_read() {
    USED_ELEMENTS_READ.store(true, Ordering::Release);
}

/// Marks non-blocking frame-capture readback (`Tx::capture_frame*` / `CaptureQueue::enqueue_raw`)
/// used.
#[inline(always)]
#[doc(hidden)] pub fn mark_frame_capture() {
    USED_FRAME_CAPTURE.store(true, Ordering::Release);
}

/// Marks the offscreen layer latch required by `t` for `El::transition` and
/// `Cx::default_transition`: shader-backed layer effects for blur or scale (including GPU
/// `LayerTransform::Affine` presence-scale hoisting), isolation-only for any other non-`none`
/// transition, and nothing for `Transition::none()`.
#[inline(always)]
pub(crate) fn mark_transition(t: &rune_motion::Transition) {
    if t.insertion.blur > 0.0
        || t.removal.blur > 0.0
        || t.insertion.scale != 1.0
        || t.removal.scale != 1.0
    {
        rune_core::render_used::mark_layer_effects();
    } else if *t != rune_motion::Transition::none() {
        rune_core::render_used::mark_layer_isolation();
    }
}

/// Marks 2D virtual-grid layout (`El::virtual_grid*`) used so 1-column `virtual_rows` keeps
/// `VirtualList::apply_grid_style` (and `USED_CSS_GRID`) unreachable under LTO.
#[inline(always)]
#[doc(hidden)] pub fn mark_virtual_grid() {
    USED_VIRTUAL_GRID.store(true, Ordering::Release);
}

/// Whether selection hooks are needed (directly or transitively through `text-edit`).
#[inline(always)]
#[doc(hidden)] pub fn selection_used() -> bool {
    #[cfg(feature = "text-edit")]
    if USED_EDIT.load(Ordering::Relaxed) {
        return true;
    }
    USED_SELECTION.load(Ordering::Relaxed)
}

/// Whether clipboard hooks are needed (directly or transitively through selection or `text-edit`).
#[inline(always)]
#[doc(hidden)] pub fn clipboard_used() -> bool {
    USED_CLIPBOARD.load(Ordering::Relaxed) || selection_used()
}

/// Whether drag-out host hooks are needed (directly or transitively through selection / `text-edit`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
#[doc(hidden)] pub fn drag_out_used() -> bool {
    USED_DRAG_OUT.load(Ordering::Relaxed) || selection_used()
}

/// Whether file-dialog presenter hooks are needed.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
#[doc(hidden)] pub fn file_dialog_used() -> bool {
    USED_FILE_DIALOG.load(Ordering::Relaxed)
}

/// Whether popup-menu hooks are needed (directly or transitively through selection / `text-edit`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
#[doc(hidden)] pub fn popup_menu_used() -> bool {
    USED_POPUP_MENU.load(Ordering::Relaxed) || selection_used()
}

/// Whether share-sheet hooks are needed.
#[inline(always)]
#[doc(hidden)] pub fn share_used() -> bool {
    USED_SHARE.load(Ordering::Relaxed)
}

/// Whether an in-app authentication session API has been used.
#[inline(always)]
#[doc(hidden)] pub fn auth_session_used() -> bool {
    USED_AUTH_SESSION.load(Ordering::Relaxed)
}

/// Whether user-presence verification has been used.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(always)]
#[doc(hidden)] pub fn user_presence_used() -> bool {
    USED_USER_PRESENCE.load(Ordering::Relaxed)
}

/// Whether platform payment sheets have been used.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(always)]
#[doc(hidden)] pub fn payment_used() -> bool {
    USED_PAYMENT.load(Ordering::Relaxed)
}

/// Whether cross-window in-app drag host hooks are needed.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
#[doc(hidden)] pub fn app_drag_used() -> bool {
    USED_APP_DRAG.load(Ordering::Relaxed)
}

/// Whether any non-empty text gradient has been applied in this process.
#[inline(always)]
#[doc(hidden)] pub fn text_gradient_used() -> bool {
    USED_TEXT_GRADIENT.load(Ordering::Acquire)
}

/// Whether any isolated subtree capture entry point has been called in this process.
#[inline(always)]
#[doc(hidden)] pub fn subtree_capture_used() -> bool {
    USED_SUBTREE_CAPTURE.load(Ordering::Acquire)
}

/// Whether any `RetainedRegion` has been constructed or mounted in this process.
#[inline(always)]
#[doc(hidden)] pub fn retained_region_used() -> bool {
    USED_RETAINED_REGION.load(Ordering::Acquire)
}

/// Whether any `Tx::read_elements*` entry point has been called in this process.
#[inline(always)]
#[doc(hidden)] pub fn elements_read_used() -> bool {
    USED_ELEMENTS_READ.load(Ordering::Acquire)
}

/// Whether any frame-capture entry point has been called in this process.
#[inline(always)]
#[doc(hidden)] pub fn frame_capture_used() -> bool {
    USED_FRAME_CAPTURE.load(Ordering::Acquire)
}

/// Whether any `El::virtual_grid*` builder has been called in this process.
#[inline(always)]
#[doc(hidden)] pub fn virtual_grid_used() -> bool {
    USED_VIRTUAL_GRID.load(Ordering::Acquire)
}
