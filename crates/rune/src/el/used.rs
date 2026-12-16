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
pub(crate) static USED_EDIT: AtomicBool = AtomicBool::new(false);
/// Set by `grid()` and `GridRow` builders.
pub(crate) static USED_GRID: AtomicBool = AtomicBool::new(false);
/// Set by `icon()`, `El::help` with icon, and inline/pill icon builders.
pub(crate) static USED_ICON: AtomicBool = AtomicBool::new(false);
/// Set by selectable-text, link, selection-menu, and `Tx` selection/primary-selection builders,
/// and by direct `runtime::hooks::register_selection()` calls outside `el`.
pub(crate) static USED_SELECTION: AtomicBool = AtomicBool::new(false);
/// Set by `ElementShader::new`, `El::shader`, and `Tx::prewarm_shader*`.
pub(crate) static USED_SHADER: AtomicBool = AtomicBool::new(false);
/// Set by `ShapeBuilder`, `El::shape`, `GridRow::shape`, and rotation/sequence `El` builders.
pub(crate) static USED_VECTOR: AtomicBool = AtomicBool::new(false);
/// Set by `El::native_surface` (and `El::video`).
#[cfg(feature = "media")]
pub(crate) static USED_VIDEO: AtomicBool = AtomicBool::new(false);
/// Set by `El::virtual_rows` and `El::virtualize` / `items`.
pub(crate) static USED_VIRTUAL: AtomicBool = AtomicBool::new(false);
/// Set by clipboard `El`/`Tx` builders (`El::on_paste*`, `El::selectable`, `Tx::copy*`, etc.).
pub(crate) static USED_CLIPBOARD: AtomicBool = AtomicBool::new(false);
/// Set by `El::drag_out`, `Tx::handoff_drag_out`, and editable pill drag-out builders.
pub(crate) static USED_DRAG_OUT: AtomicBool = AtomicBool::new(false);
/// Set by `DropSpec::default` on macOS so ImageIO TIFF-to-PNG transcoding stays lazy.
#[cfg(target_os = "macos")]
pub(crate) static USED_TIFF_TO_PNG: AtomicBool = AtomicBool::new(false);
/// Set by `Tx::snapshot_static_html` and `Tx::snapshot_static_html_erased`.
#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", test))]
pub(crate) static USED_STATIC_HTML_SNAPSHOT: AtomicBool = AtomicBool::new(false);
/// Set by file-dialog, photo-picker, and `FileDialogs` builders.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) static USED_FILE_DIALOG: AtomicBool = AtomicBool::new(false);
/// Set by `PopupMenu` and `Tx::popup_menu*` / `Tx::resolve_popup_menu` builders.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) static USED_POPUP_MENU: AtomicBool = AtomicBool::new(false);
/// Set by `Share` and `Tx::share` builders.
pub(crate) static USED_SHARE: AtomicBool = AtomicBool::new(false);
/// Set by `UserPresenceOptions` and `Tx::request_user_presence` builders.
pub(crate) static USED_USER_PRESENCE: AtomicBool = AtomicBool::new(false);
/// Set by `El::native_view`, `El::native_view_under`, and `NativeView` hosting builders.
pub(crate) static USED_NATIVE_VIEW: AtomicBool = AtomicBool::new(false);
/// Set by `DragPayload::new` (and `DragPayload::tagged`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) static USED_APP_DRAG: AtomicBool = AtomicBool::new(false);

/// Marks the text-editing subsystem used and preserves immediate `LAYER_EFFECTS_HOOK`
/// registration (matching `register_edit_cold`).
#[inline(always)]
pub(crate) fn mark_edit() {
    #[cfg(feature = "text-edit")]
    {
        USED_EDIT.store(true, Ordering::Relaxed);
        rune_core::render_used::mark_layer_effects();
    }
}

/// Marks the terminal grid subsystem used.
#[inline(always)]
pub(crate) fn mark_grid() {
    USED_GRID.store(true, Ordering::Relaxed);
}

/// Marks the SVG icon subsystem used.
#[inline(always)]
pub(crate) fn mark_icon() {
    USED_ICON.store(true, Ordering::Relaxed);
}

/// Marks the text-selection subsystem used and preserves immediate `LAYER_EFFECTS_HOOK`
/// registration (matching `register_selection_cold`).
#[inline(always)]
pub(crate) fn mark_selection() {
    USED_SELECTION.store(true, Ordering::Relaxed);
    rune_core::render_used::mark_layer_effects();
}

/// Marks the custom element-shader subsystem and the lazy runtime WGSL compiler latch used
/// (matching `register_shader_cold` and `rune_gpu::register_metal_wgsl_compiler`'s contract).
#[inline(always)]
pub(crate) fn mark_shader() {
    USED_SHADER.store(true, Ordering::Relaxed);
    rune_core::render_used::mark_wgsl_compiler();
}

/// Marks the vector/shape/Lottie subsystem used.
#[inline(always)]
pub(crate) fn mark_vector() {
    USED_VECTOR.store(true, Ordering::Relaxed);
}

/// Marks the video/native-surface subsystem used.
#[cfg(feature = "media")]
#[inline(always)]
pub(crate) fn mark_video() {
    USED_VIDEO.store(true, Ordering::Relaxed);
}

/// Marks the virtual-list/items subsystem used and preserves immediate `LAYER_EFFECTS_HOOK`
/// registration (matching `register_virtual_cold`).
#[inline(always)]
pub(crate) fn mark_virtual() {
    USED_VIRTUAL.store(true, Ordering::Relaxed);
    rune_core::render_used::mark_layer_effects();
}

/// Marks the clipboard subsystem used.
#[inline(always)]
pub(crate) fn mark_clipboard() {
    USED_CLIPBOARD.store(true, Ordering::Relaxed);
}

/// Marks the OS drag-out subsystem used.
#[inline(always)]
pub(crate) fn mark_drag_out() {
    USED_DRAG_OUT.store(true, Ordering::Relaxed);
}

/// Marks the macOS TIFF-to-PNG transcoder hook used.
#[cfg(target_os = "macos")]
#[inline(always)]
pub(crate) fn mark_tiff_to_png() {
    USED_TIFF_TO_PNG.store(true, Ordering::Relaxed);
}

/// Marks the static-HTML snapshot subsystem used.
#[inline(always)]
pub(crate) fn mark_static_html_snapshot() {
    #[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", test))]
    USED_STATIC_HTML_SNAPSHOT.store(true, Ordering::Relaxed);
}

/// Marks the file-dialog subsystem used.
#[inline(always)]
pub(crate) fn mark_file_dialog() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    USED_FILE_DIALOG.store(true, Ordering::Relaxed);
}

/// Marks the popup-menu subsystem used and preserves immediate `LAYER_EFFECTS_HOOK`
/// registration (matching `register_popup_menu_cold`).
#[inline(always)]
pub(crate) fn mark_popup_menu() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        USED_POPUP_MENU.store(true, Ordering::Relaxed);
        rune_core::render_used::mark_layer_effects();
    }
}

/// Marks the share-sheet subsystem used.
#[inline(always)]
pub(crate) fn mark_share() {
    USED_SHARE.store(true, Ordering::Relaxed);
}

/// Marks the user-presence subsystem used.
#[inline(always)]
pub(crate) fn mark_user_presence() {
    USED_USER_PRESENCE.store(true, Ordering::Relaxed);
}

/// Marks the native-view hosting subsystem used.
#[inline(always)]
pub(crate) fn mark_native_view() {
    USED_NATIVE_VIEW.store(true, Ordering::Relaxed);
}

/// Marks the in-app drag subsystem used.
#[inline(always)]
pub(crate) fn mark_app_drag() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    USED_APP_DRAG.store(true, Ordering::Relaxed);
}

/// Whether selection hooks are needed (directly or transitively through `text-edit`).
#[inline(always)]
pub(crate) fn selection_used() -> bool {
    #[cfg(feature = "text-edit")]
    if USED_EDIT.load(Ordering::Relaxed) {
        return true;
    }
    USED_SELECTION.load(Ordering::Relaxed)
}

/// Whether clipboard hooks are needed (directly or transitively through selection or `text-edit`).
#[inline(always)]
pub(crate) fn clipboard_used() -> bool {
    USED_CLIPBOARD.load(Ordering::Relaxed) || selection_used()
}

/// Whether drag-out host hooks are needed (directly or transitively through `text-edit`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
pub(crate) fn drag_out_used() -> bool {
    #[cfg(feature = "text-edit")]
    if USED_EDIT.load(Ordering::Relaxed) {
        return true;
    }
    USED_DRAG_OUT.load(Ordering::Relaxed)
}

/// Whether file-dialog presenter hooks are needed.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
pub(crate) fn file_dialog_used() -> bool {
    USED_FILE_DIALOG.load(Ordering::Relaxed)
}

/// Whether popup-menu hooks are needed (directly or transitively through selection / `text-edit`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
pub(crate) fn popup_menu_used() -> bool {
    USED_POPUP_MENU.load(Ordering::Relaxed) || selection_used()
}

/// Whether share-sheet hooks are needed.
#[inline(always)]
pub(crate) fn share_used() -> bool {
    USED_SHARE.load(Ordering::Relaxed)
}

/// Whether user-presence verification has been used.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(always)]
pub(crate) fn user_presence_used() -> bool {
    USED_USER_PRESENCE.load(Ordering::Relaxed)
}

/// Whether cross-window in-app drag host hooks are needed.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(always)]
pub(crate) fn app_drag_used() -> bool {
    USED_APP_DRAG.load(Ordering::Relaxed)
}
