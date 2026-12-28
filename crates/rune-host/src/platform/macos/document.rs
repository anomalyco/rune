//! AppKit document-window properties (`NSWindow.representedURL`, title-from-file, and
//! `NSWindow.documentEdited`), applied without filesystem I/O in the frame loop.

use std::path::Path;

use rune_objc::app_kit::NSWindow;
use rune_objc::foundation::NSURL;
use rune_objc::{NSString, Retained};

use crate::window::spec::{represented_file_title, represented_path_is_dir};


/// Small seam over `NSWindow` so unit tests verify URL construction, title-from-file
/// derivation, clearing, and edited-state updates without opening a native window.
#[doc(hidden)] pub trait DocumentTarget {
    fn set_represented_url(&self, url: Option<&NSURL>);
    fn set_title(&self, title: &NSString);
    fn set_document_edited(&self, edited: bool);
}

impl DocumentTarget for NSWindow {
    fn set_represented_url(&self, url: Option<&NSURL>) {
        self.set_represented_url(url);
    }

    fn set_title(&self, title: &NSString) {
        self.set_title(title);
    }

    fn set_document_edited(&self, edited: bool) {
        self.set_document_edited(edited);
    }
}

/// Constructs a file `NSURL` from `path` using `+[NSURL fileURLWithPath:isDirectory:]`, which
/// performs pure string construction with no filesystem `stat`. Returns `None` for empty paths.
#[doc(hidden)] pub fn file_url(path: &Path) -> Option<Retained<NSURL>> {
    if path.as_os_str().is_empty() {
        return None;
    }
    let raw = path.to_string_lossy();
    let ns_path = NSString::from_str(&raw);
    NSURL::file_url_with_path_is_directory(&ns_path, represented_path_is_dir(path))
}

#[doc(hidden)] pub fn apply_represented_file_to(
    target: &impl DocumentTarget,
    path: Option<&Path>,
    title_from_file: bool,
    fallback_title: Option<&str>,
) {
    let url = path.and_then(file_url);
    target.set_represented_url(url.as_deref());
    if title_from_file {
        if let Some(title) = path.and_then(represented_file_title) {
            target.set_title(&NSString::from_str(&title));
        } else if let Some(fallback) = fallback_title {
            target.set_title(&NSString::from_str(fallback));
        }
    }
}

#[doc(hidden)] pub fn apply_document_edited_to(target: &impl DocumentTarget, edited: bool) {
    target.set_document_edited(edited);
}

/// Applies `represented_file` (and optionally derives the title) to an `NSWindow` or adopted
/// `NSPanel`.
#[doc(hidden)] pub fn apply_represented_file(
    window: &NSWindow,
    path: Option<&Path>,
    title_from_file: bool,
    fallback_title: Option<&str>,
) {
    apply_represented_file_to(window, path, title_from_file, fallback_title);
}

/// Applies `documentEdited` to an `NSWindow` or adopted `NSPanel`.
#[doc(hidden)] pub fn apply_document_edited(window: &NSWindow, edited: bool) {
    apply_document_edited_to(window, edited);
}

/// Updates `representedURL` (and title when `title_from_file`) on a winit window or its
/// adopted `NSPanel`.
#[doc(hidden)] pub fn set_represented_file(
    window: &winit::window::Window,
    path: Option<&Path>,
    title_from_file: bool,
    fallback_title: Option<&str>,
) {
    if let Some(window) = super::geometry::rune_ns_window(window) {
        apply_represented_file_to(&*window, path, title_from_file, fallback_title);
    }
}

/// Updates `documentEdited` on a winit window or its adopted `NSPanel`.
#[doc(hidden)] pub fn set_document_edited(window: &winit::window::Window, edited: bool) {
    if let Some(window) = super::geometry::rune_ns_window(window) {
        apply_document_edited_to(&*window, edited);
    }
}

/// Syncs the focused editable text field's `(can_undo, can_redo)` state and the window's
/// `Tx::set_standard_undo_state` override for `RuneView::validateMenuItem:`.
#[doc(hidden)] pub fn sync_standard_undo_state(
    window: &winit::window::Window,
    text_history: Option<(bool, bool)>,
    window_override: Option<&rune_el::StandardUndoState>,
) {
    if let Some(view) = super::geometry::rune_content_view(window) {
        let addr = std::ptr::from_ref::<rune_objc::app_kit::NSView>(&*view).addr();
        crate::app::menu::undo::set_view_standard_undo_state(addr, text_history, window_override);
    }
}

/// Updates only the window's `Tx::set_standard_undo_state` override while preserving the last
/// synced focused-field undo history until a stale view finishes rebuilding.
#[doc(hidden)] pub fn sync_standard_undo_window_override(
    window: &winit::window::Window,
    window_override: Option<&rune_el::StandardUndoState>,
) {
    if let Some(view) = super::geometry::rune_content_view(window) {
        let addr = std::ptr::from_ref::<rune_objc::app_kit::NSView>(&*view).addr();
        crate::app::menu::undo::set_view_standard_undo_window_override(addr, window_override);
    }
}
