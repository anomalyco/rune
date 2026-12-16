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
/// Set by `ShapeBuilder`, `El::shape`, and `GridRow::shape`.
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

/// Marks the text-editing subsystem used and preserves immediate `LAYER_EFFECTS_HOOK`
/// registration (matching `register_edit_cold`).
#[inline(always)]
pub(crate) fn mark_edit() {
    #[cfg(feature = "text-edit")]
    {
        USED_EDIT.store(true, Ordering::Relaxed);
        rune_render::layers::register_layer_effects();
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
    rune_render::layers::register_layer_effects();
}

/// Marks the custom element-shader subsystem used and preserves eager WGSL compiler registration
/// (matching `register_shader_cold` and `rune_gpu::register_metal_wgsl_compiler`'s contract).
/// `W0-6c PR 2` moves the eager compiler call behind a `rune-core` hook when splitting `rune-el`.
#[inline(always)]
pub(crate) fn mark_shader() {
    USED_SHADER.store(true, Ordering::Relaxed);
    crate::gpu::register_wgsl_compiler();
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
    rune_render::layers::register_layer_effects();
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
