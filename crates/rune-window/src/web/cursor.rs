//! CSS cursor application for Web canvases.
//!
//! Named [`CursorIcon`]s map directly to CSS keywords via [`CursorIcon::name`]; [`Cursor::Custom`]
//! falls back to `"default"` because Rune's web cursor layer applies PNG `Blob` `image-set(...)`
//! cursors directly on the canvas element.

use web_sys::HtmlCanvasElement;

use crate::cursor::{Cursor, CursorIcon};

/// Manages the CSS `cursor` style property on a Web canvas element.
pub(crate) struct WebCursorHandler {
    canvas: HtmlCanvasElement,
    cursor: Cursor,
    visible: bool,
}

impl WebCursorHandler {
    /// Creates a cursor handler bound to `canvas` with the default arrow cursor.
    pub(crate) fn new(canvas: HtmlCanvasElement) -> Self {
        Self { canvas, cursor: Cursor::Icon(CursorIcon::Default), visible: true }
    }

    /// Updates the active cursor and refreshes CSS if visible.
    pub(crate) fn set_cursor(&mut self, cursor: Cursor) {
        if self.cursor == cursor {
            return;
        }
        self.cursor = cursor;
        if self.visible {
            self.apply();
        }
    }

    /// Toggles cursor visibility (`"none"` when hidden).
    pub(crate) fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        self.apply();
    }

    /// Writes the active CSS `cursor` property onto the canvas style.
    pub(crate) fn apply(&self) {
        let css = if !self.visible {
            "none"
        } else {
            match &self.cursor {
                Cursor::Icon(icon) => icon.name(),
                Cursor::Custom(custom) => {
                    if custom.source().rgba().chunks_exact(4).all(|px| px[3] == 0) {
                        "none"
                    } else {
                        CursorIcon::Default.name()
                    }
                }
            }
        };
        let style = self.canvas.style();
        if css == "default" {
            style.remove_property("cursor").ok();
        } else {
            style.set_property("cursor", css).ok();
        }
    }
}