//! Single-`Rc` type-erased handles and additive `El` setters for external OS/web file & text drop
//! payload handlers (`on_drop_files`, `on_drop_file_handles`, `on_drop_text`, `on_drop_rejected`,
//! `on_drop_rejected_file_handles`, `accepts_drag`) and in-app [`DragPayload`] drag/drop handlers
//! (`on_drag_payload`, `draggable`, `drag_preview`, `accepts_payload`, `on_payload_drag_start`,
//! `on_payload_drag_end`, `on_payload_hover`, `on_payload_drop`).

use std::path::PathBuf;

use rune_transfer::FileHandle;
use crate::app_drag::{
    AcceptsPayloadFn, DragPayload, PayloadBuildFn, PayloadDragEndFn, PayloadDragOutcome,
    PayloadDragStartFn, PayloadDropFn, PayloadHover, PayloadHoverFn, PreviewBuildFn,
};
use crate::el::drop::{AcceptsDragFn, DropFileHandlesFn, DropFilesFn, DropTextFn};
use crate::el::{El, PointerEvent, Tx};

use super::handles::{define_erased_handler, define_erased_ref_handler};
use super::setters::el_handler_setters;

define_erased_handler! {
    // ── External OS/web file & text drop handles ─────────────────────────────────────────────────

    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &[PathBuf], &mut Tx)`.
    ///
    /// Fits [`El::on_drop_files_handler`] and [`El::on_drop_rejected_handler`].
    "a" DropFilesHandler(DropFilesFn): fn(files: &[PathBuf], tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &[FileHandle], &mut Tx)`.
    ///
    /// Fits [`El::on_drop_file_handles_handler`] and [`El::on_drop_rejected_file_handles_handler`].
    "a" DropFileHandlesHandler(DropFileHandlesFn): fn(files: &[FileHandle], tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature `(&mut S, &str, &mut Tx)`.
    ///
    /// Fits [`El::on_drop_text_handler`].
    "a" DropTextHandler(DropTextFn): fn(text: &str, tx: &mut Tx);

    // ── In-app DragPayload mutable handles ───────────────────────────────────────────────────────

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &DragPayload, &mut Tx)`.
    ///
    /// Fits [`El::on_payload_drag_start_handler`].
    "a" PayloadDragStartHandler(PayloadDragStartFn): fn(payload: &DragPayload, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, PayloadDragOutcome, &mut Tx)`.
    ///
    /// Fits [`El::on_payload_drag_end_handler`].
    "a" PayloadDragEndHandler(PayloadDragEndFn): fn(outcome: PayloadDragOutcome, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &PayloadHover, &mut Tx)`.
    ///
    /// Fits [`El::on_payload_hover_handler`].
    "a" PayloadHoverHandler(PayloadHoverFn): fn(hover: &PayloadHover, tx: &mut Tx);

    /// Opaque, cheaply cloneable single-`Rc` handler with signature
    /// `(&mut S, &DragPayload, PointerEvent, &mut Tx)`.
    ///
    /// Fits [`El::on_payload_drop_handler`].
    "a" PayloadDropHandler(PayloadDropFn): fn(payload: &DragPayload, point: PointerEvent, tx: &mut Tx);
}

define_erased_ref_handler! {
    /// Opaque, cheaply cloneable single-`Rc` read-only predicate with signature
    /// `(&S, &[PathBuf]) -> bool`.
    ///
    /// Fits [`El::accepts_drag_handler`].
    "an" AcceptsDragHandler(AcceptsDragFn): fn(paths: &[PathBuf]) -> bool;

    /// Opaque, cheaply cloneable single-`Rc` read-only builder with signature
    /// `(&S) -> Option<DragPayload>`.
    ///
    /// Fits [`El::on_drag_payload_handler`] and [`El::draggable_handler`].
    "a" DragPayloadHandler(PayloadBuildFn): fn() -> Option<DragPayload>;

    /// Opaque, cheaply cloneable single-`Rc` read-only builder with signature `(&S) -> El`.
    ///
    /// Fits [`El::drag_preview_handler`].
    "a" DragPreviewHandler(PreviewBuildFn): fn() -> El;

    /// Opaque, cheaply cloneable single-`Rc` read-only predicate with signature
    /// `(&S, &DragPayload) -> bool`.
    ///
    /// Fits [`El::accepts_payload_handler`].
    "an" AcceptsPayloadHandler(AcceptsPayloadFn): fn(payload: &DragPayload) -> bool;
}

// ── Additive El setters ──────────────────────────────────────────────────────────────────────

impl El {
    el_handler_setters! {
        /// [`El::on_drop_files`] accepting a pre-erased [`DropFilesHandler`] without an extra `Rc`
        /// allocation.
        [boxed(drop)] on_drop_files_handler(handler: DropFilesHandler) => on_drop;

        /// [`El::on_drop_file_handles`] accepting a pre-erased [`DropFileHandlesHandler`] without an
        /// extra `Rc` allocation.
        [boxed(drop)] on_drop_file_handles_handler(handler: DropFileHandlesHandler) => on_drop_handles;

        /// [`El::on_drop_text`] accepting a pre-erased [`DropTextHandler`] without an extra `Rc`
        /// allocation.
        [boxed(drop)] on_drop_text_handler(handler: DropTextHandler) => on_drop_text;

        /// [`El::on_drop_rejected`] accepting a pre-erased [`DropFilesHandler`] without an extra `Rc`
        /// allocation.
        [boxed(drop)] on_drop_rejected_handler(handler: DropFilesHandler) => on_reject;

        /// [`El::on_drop_rejected_file_handles`] accepting a pre-erased [`DropFileHandlesHandler`]
        /// without an extra `Rc` allocation.
        [boxed(drop)] on_drop_rejected_file_handles_handler(handler: DropFileHandlesHandler) => on_reject_handles;

        /// [`El::accepts_drag`] accepting a pre-erased [`AcceptsDragHandler`] without an extra `Rc`
        /// allocation.
        [boxed(drop)] accepts_drag_handler(handler: AcceptsDragHandler) => accepts_drag;

        /// [`El::accepts_payload`] accepting a pre-erased [`AcceptsPayloadHandler`] without an extra
        /// `Rc` allocation.
        [boxed(app_drop)] accepts_payload_handler(handler: AcceptsPayloadHandler) => accepts;

        /// [`El::on_payload_drag_start`] accepting a pre-erased [`PayloadDragStartHandler`] without an
        /// extra `Rc` allocation.
        [boxed(app_drag)] on_payload_drag_start_handler(handler: PayloadDragStartHandler) => on_start;

        /// [`El::on_payload_drag_end`] accepting a pre-erased [`PayloadDragEndHandler`] without an
        /// extra `Rc` allocation.
        [boxed(app_drag)] on_payload_drag_end_handler(handler: PayloadDragEndHandler) => on_end;

        /// [`El::on_payload_hover`] accepting a pre-erased [`PayloadHoverHandler`] without an extra
        /// `Rc` allocation.
        [boxed(app_drop)] on_payload_hover_handler(handler: PayloadHoverHandler) => on_hover;
    }

    /// [`El::on_drag_payload`] accepting a pre-erased [`DragPayloadHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn on_drag_payload_handler(mut self, handler: DragPayloadHandler) -> Self {
        rune_core::render_used::mark_layer_effects();
        self.handlers.app_drag.get_or_insert_default().payload = Some(handler.0);
        self
    }

    /// [`El::drag_preview`] accepting a pre-erased [`DragPreviewHandler`] without an extra `Rc`
    /// allocation.
    #[inline]
    pub fn drag_preview_handler(mut self, handler: DragPreviewHandler) -> Self {
        rune_core::render_used::mark_layer_effects();
        self.handlers.app_drag.get_or_insert_default().preview_el = Some(handler.0);
        self
    }

    /// [`El::on_payload_drop`] accepting a pre-erased [`PayloadDropHandler`] without an extra `Rc`
    /// allocation.
    ///
    /// Replaces any previously installed drop handler on this element while preserving any payload
    /// type filter(s) already registered by [`El::on_payload_drop_as`].
    #[inline]
    pub fn on_payload_drop_handler(mut self, handler: PayloadDropHandler) -> Self {
        rune_core::render_used::mark_layer_effects();
        self.handlers
            .app_drop
            .get_or_insert_default()
            .drops
            .set_untyped(handler.0);
        self
    }

    /// Alias for [`El::on_drag_payload_handler`], matching [`El::draggable`].
    #[inline]
    pub fn draggable_handler(self, handler: DragPayloadHandler) -> Self {
        rune_core::render_used::mark_layer_effects();
        self.on_drag_payload_handler(handler)
    }
}

#[cfg(test)]
#[path = "erased_drag_tests.rs"]
mod erased_drag_tests;
