//! External MIME-offer drop targets (`El::on_drop_offer`), bounded async payload reads
//! (`Tx::read_drop_format`, `Tx::cancel_drop_read`), and deferred drop completion
//! (`Tx::finish_drop`).

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use rune_transfer::pipe::ReadOutcome;

use super::{DropDescription, FileDragId};
use crate::drag_out::{DragOperation, DragOperations};
use crate::el::{El, Tx};
use crate::states::{StateAccess, downcast};

/// Hard upper bound on a single [`Tx::read_drop_format`] payload (64 MiB).
pub const MAX_DROP_FORMAT_BYTES: usize = 64 * 1024 * 1024;

/// Hard upper bound on a single [`El::preview_drop_uris`] hover preview (1 MiB).
pub const MAX_DROP_URI_PREVIEW_BYTES: usize = 1024 * 1024;

/// Why a bounded [`Tx::read_drop_format`] call did not return bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DropReadError {
    /// The requested MIME format is not offered, the drop offer is no longer open, or the current
    /// platform does not support external MIME-offer reads.
    Unavailable,
    /// The source sent more than `max_bytes` (clamped to [`MAX_DROP_FORMAT_BYTES`]); streaming
    /// backends stop reading early as soon as the limit is crossed.
    TooLarge,
    /// No data arrived within the backend's idle timeout (before the first byte or between
    /// chunks).
    TimedOut,
    /// The read was cancelled via [`Tx::cancel_drop_read`], superseded by a newer read or drag, or
    /// aborted when the offer was closed with [`Tx::finish_drop`].
    Cancelled,
    /// The underlying OS transport, pipe, or worker failed.
    Failed,
}

impl DropReadError {
    /// Converts a bounded pipe read outcome into a typed drop-read result.
    #[doc(hidden)]
    pub fn from_pipe_outcome(outcome: Option<ReadOutcome>) -> Result<Vec<u8>, Self> {
        match outcome {
            Some(ReadOutcome::Bytes(bytes)) => Ok(bytes),
            Some(ReadOutcome::TooLarge) => Err(Self::TooLarge),
            Some(ReadOutcome::TimedOut) => Err(Self::TimedOut),
            Some(ReadOutcome::Error) => Err(Self::Failed),
            None => Err(Self::Cancelled),
        }
    }
}

impl fmt::Display for DropReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("drop format unavailable"),
            Self::TooLarge => f.write_str("drop payload exceeded byte limit"),
            Self::TimedOut => f.write_str("drop read timed out"),
            Self::Cancelled => f.write_str("drop read cancelled"),
            Self::Failed => f.write_str("drop read failed"),
        }
    }
}

impl std::error::Error for DropReadError {}

/// Metadata for an external MIME-offer drop passed to [`El::on_drop_offer`].
///
/// The underlying OS offer stays open after `on_drop_offer` returns so the app can request one or
/// more formats (for example retrying a fallback MIME when the first read fails) with
/// [`Tx::read_drop_format`], cancel an in-flight read with [`Tx::cancel_drop_read`], and finish or
/// reject the drop with [`Tx::finish_drop`].
#[derive(Clone, Copy, Debug)]
pub struct DropOffer<'a> {
    id: FileDragId,
    mimes: &'a [String],
    allowed: DragOperations,
    operation: Option<DragOperation>,
}

impl<'a> DropOffer<'a> {
    #[doc(hidden)]
    pub fn new(
        id: FileDragId,
        mimes: &'a [String],
        allowed: DragOperations,
        operation: Option<DragOperation>,
    ) -> Self {
        Self { id, mimes, allowed, operation }
    }

    /// Monotonic identifier of this drop session, passed to [`Tx::read_drop_format`],
    /// [`Tx::cancel_drop_read`], and [`Tx::finish_drop`].
    #[inline]
    pub fn id(&self) -> FileDragId { self.id }

    /// MIME types advertised by the external drag source, in offer order without duplicates.
    #[inline]
    pub fn mimes(&self) -> &'a [String] { self.mimes }

    /// Returns `true` when `mime` is listed in [`Self::mimes`].
    #[inline]
    pub fn has_mime(&self, mime: &str) -> bool {
        self.mimes.iter().any(|m| m == mime)
    }

    /// Operations allowed by the drag source.
    #[inline]
    pub fn allowed(&self) -> DragOperations { self.allowed }

    /// Chosen or compositor-selected [`DragOperation`] for this drop, if any.
    #[inline]
    pub fn operation(&self) -> Option<DragOperation> { self.operation }
}

/// One outbound bounded MIME-offer payload read queued by [`Tx::read_drop_format`].
///
/// Native Linux hosts drain and settle these automatically; custom and headless hosts can drain
/// them with `Runtime::take_drop_read_requests` and answer with `Runtime::complete_drop_read`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DropReadRequest {
    /// Monotonic identifier of this read attempt, passed back to `Runtime::complete_drop_read`.
    pub read_id: u64,
    /// Identifier of the open drop offer being read.
    pub drag_id: FileDragId,
    /// Requested MIME type string (for example `"image/png"` or `"text/uri-list"`).
    pub mime: String,
    /// Maximum payload bytes to accept (already clamped to [`MAX_DROP_FORMAT_BYTES`]).
    pub max_bytes: usize,
}

impl DropReadRequest {
    #[doc(hidden)]
    pub fn from_parts(read_id: u64, drag_id: FileDragId, mime: String, max_bytes: usize) -> Self {
        Self { read_id, drag_id, mime, max_bytes }
    }
}

#[doc(hidden)]
pub type DropOfferFn = Rc<dyn Fn(crate::states::States<'_>, &DropOffer<'_>, &mut Tx)>;
#[doc(hidden)]
pub type DropReadFn =
    Box<dyn FnOnce(crate::states::States<'_>, Result<Vec<u8>, DropReadError>, &mut Tx)>;

/// A [`Tx::read_drop_format`] callback. `Tx` is `Clone`; clones share it and the runtime takes it
/// once.
#[derive(Clone)]
#[doc(hidden)]
pub struct DropFormatRead(Rc<Cell<Option<DropReadFn>>>);

impl DropFormatRead {
    #[doc(hidden)]
    pub fn take(&self) -> Option<DropReadFn> { self.0.take() }
}

impl fmt::Debug for DropFormatRead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DropFormatRead")
    }
}

/// Ordered `Tx::read_drop_format` / `Tx::cancel_drop_read` operations queued during one handler.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum PendingDropReadOp {
    Read {
        drag_id: FileDragId,
        mime: String,
        max_bytes: usize,
        cb: DropFormatRead,
    },
    Cancel(FileDragId),
}

impl<'a> super::DropInfo<'a> {
    /// Raw `text/uri-list` preview bytes for the active hovering MIME-offer drag when this target
    /// opted in via [`El::preview_drop_uris`] and the bounded read succeeded.
    ///
    /// Returns `None` by default, while the preview is still in flight, when `text/uri-list` is
    /// not offered, or when the preview was unavailable, oversized, or timed out so targets can
    /// retain provisional feedback and validate again on drop.
    #[inline]
    pub fn uri_list(&self) -> Option<&'a [u8]> {
        self.uri_list
    }

    /// Iterates raw, un-decoded UTF-8 URI entries from [`Self::uri_list`] in RFC 2483 order.
    ///
    /// Strips trailing NUL bytes and `\r`, skips blank lines and `#` comment lines, and preserves
    /// every scheme (such as `file://`, `sftp://`, `smb://`, and `trash:///`) along with its
    /// original percent-encoding. Yields nothing when [`Self::uri_list`] is `None`.
    pub fn uris(&self) -> impl Iterator<Item = &'a str> + use<'a> {
        let mut raw = self.uri_list.unwrap_or(&[]);
        while let Some(rest) = raw.strip_suffix(&[0]) {
            raw = rest;
        }
        raw.split(|&b| b == b'\n').filter_map(|line| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() || line.starts_with(b"#") {
                return None;
            }
            std::str::from_utf8(line).ok()
        })
    }
}

impl El {
    #[inline(never)]
    fn set_on_drop_offer_inner(mut self, f: DropOfferFn) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.drop.get_or_insert_default().on_drop_offer = Some(f);
        self
    }

    #[inline(never)]
    fn set_preview_drop_uris_inner(mut self, max_bytes: usize) -> Self {
        let clamped = max_bytes.min(MAX_DROP_URI_PREVIEW_BYTES);
        if clamped == 0 {
            if let Some(drop) = self.handlers.drop.as_deref_mut() {
                drop.preview_uri_list_bytes = 0;
            }
        } else {
            self.handlers.drop.get_or_insert_default().preview_uri_list_bytes = clamped;
        }
        self
    }

    /// Opt this drop target in to a bounded, asynchronous `text/uri-list` preview during hover.
    ///
    /// By default, external MIME-offer drags ([`El::on_drop_offer`]) read zero payload bytes while
    /// hovering. Calling `preview_drop_uris(max_bytes)` with a non-zero cap (clamped to
    /// [`MAX_DROP_URI_PREVIEW_BYTES`], 1 MiB) requests only `text/uri-list` when a hovering offer
    /// advertises it, with a short per-chunk idle timeout. Pass `0` to disable previewing.
    ///
    /// When the preview arrives, [`El::drop_feedback`] (and [`El::on_drop_move`], if registered)
    /// refreshes automatically even while the pointer is stationary, exposing raw bytes through
    /// [`DropInfo::uri_list`](super::DropInfo::uri_list) and raw URI lines through
    /// [`DropInfo::uris`](super::DropInfo::uris). If the preview is unavailable, exceeds
    /// `max_bytes`, or times out, provisional feedback is retained. Stale results are discarded on
    /// leave or offer replacement, previewing never accepts or finishes the drop, and a complete
    /// preview is kept as a fallback if a single-shot source fails a post-drop
    /// [`Tx::read_drop_format`] for `text/uri-list`.
    ///
    /// Supported on Linux (Wayland and X11 XDND). On other platforms this hook is a no-op and
    /// [`DropInfo::uri_list`](super::DropInfo::uri_list) stays `None`.
    #[inline]
    pub fn preview_drop_uris(self, max_bytes: usize) -> Self {
        self.set_preview_drop_uris_inner(max_bytes)
    }

    /// Take an external drag-and-drop MIME offer dropped on this element (for example an
    /// `image/png` dragged from a browser or a `text/uri-list` carrying non-local `sftp://`,
    /// `smb://`, or `trash:///` URIs).
    ///
    /// During hover, inspect the advertised formats via [`DropInfo::mimes`](super::DropInfo::mimes)
    /// inside [`El::drop_feedback`] and return [`DropFeedback::none`](super::DropFeedback::none)
    /// to reject unsupported offers without reading any payload bytes. When dropped, `f` receives a
    /// [`DropOffer`] whose OS offer remains open until [`Tx::finish_drop`] is called (or a new drag
    /// enters / the window closes). Call [`Tx::read_drop_format`] to read raw bytes for a chosen
    /// MIME type with a byte cap and idle timeout; on failure, you may call `read_drop_format`
    /// again on the same [`FileDragId`] to try a fallback MIME before calling [`Tx::finish_drop`].
    ///
    /// Precedence on mixed offers: local-file targets ([`El::on_drop_files`],
    /// [`El::on_drop_file_handles`]) win when local `file://` paths are offered and a file target
    /// is mounted; `on_drop_offer` beats [`El::on_drop_text`] and editable text inputs; and no
    /// payload bytes are read during hover for MIME-offer drags.
    ///
    /// Supported on Linux (Wayland and X11 XDND, including `INCR` transfers). On other platforms
    /// this hook is a no-op and [`Tx::read_drop_format`] yields [`DropReadError::Unavailable`].
    #[inline]
    pub fn on_drop_offer<S: 'static>(
        self,
        f: impl Fn(&mut S, &DropOffer<'_>, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_drop_offer_inner(Rc::new(move |s, offer, tx| {
            f(downcast::<S>(s), offer, tx)
        }))
    }
}

impl Tx {
    #[inline(never)]
    fn push_drop_read(&mut self, drag_id: FileDragId, mime: String, max_bytes: usize, f: DropReadFn) {
        self.cold_mut().drop_read_ops.push(PendingDropReadOp::Read {
            drag_id,
            mime,
            max_bytes: max_bytes.min(MAX_DROP_FORMAT_BYTES),
            cb: DropFormatRead(Rc::new(Cell::new(Some(f)))),
        });
    }

    /// Asynchronously reads raw bytes for `mime` from an open external drop offer `id` (received
    /// in [`El::on_drop_offer`]), stopping early with [`DropReadError::TooLarge`] once more than
    /// `max_bytes` (clamped to [`MAX_DROP_FORMAT_BYTES`]) arrive, or [`DropReadError::TimedOut`]
    /// when the source goes silent between chunks.
    ///
    /// Starting a new read on `id` while an earlier read is still in flight cancels the earlier
    /// read with [`DropReadError::Cancelled`]. The offer stays open after `f` runs so the app can
    /// try a fallback format on error; call [`Tx::finish_drop`] once done. Calling this with a
    /// stale `id`, an unadvertised `mime`, or on a platform without MIME-offer support delivers
    /// [`DropReadError::Unavailable`] on a later frame.
    pub fn read_drop_format<S: 'static>(
        &mut self,
        id: FileDragId,
        mime: impl Into<String>,
        max_bytes: usize,
        f: impl FnOnce(&mut S, Result<Vec<u8>, DropReadError>, &mut Tx) + 'static,
    ) {
        self.push_drop_read(
            id,
            mime.into(),
            max_bytes,
            Box::new(move |s, res, tx| {
                if let Some(s) = s.cast::<S>() {
                    f(s, res, tx);
                }
            }),
        );
    }

    /// [`Self::read_drop_format`] delivering the active state via [`StateAccess`] so non-generic
    /// handlers can read drop-offer payloads without naming `S`.
    pub fn read_drop_format_erased(
        &mut self,
        id: FileDragId,
        mime: impl Into<String>,
        max_bytes: usize,
        f: impl FnOnce(StateAccess<'_>, Result<Vec<u8>, DropReadError>, &mut Tx) + 'static,
    ) {
        self.push_drop_read(
            id,
            mime.into(),
            max_bytes,
            Box::new(move |s, res, tx| f(StateAccess::new(s), res, tx)),
        );
    }

    /// Cancels any in-flight [`Tx::read_drop_format`] for drop offer `id`, delivering
    /// [`DropReadError::Cancelled`] to its callback while keeping the offer open so the app can
    /// request a fallback MIME or close it with [`Tx::finish_drop`].
    pub fn cancel_drop_read(&mut self, id: FileDragId) {
        self.cold_mut().drop_read_ops.push(PendingDropReadOp::Cancel(id));
    }

    /// In [`El::on_drop_hover`] (`true`), [`El::on_drop_move`], or
    /// [`El::on_drop_rejected_hover`] (`true`): set the [`DragOperation`] this target offers
    /// to the OS (`Copy`, `Move`, `Link`, or `None` to refuse the drop). Constrained to
    /// [`Tx::drag_operations`] and cleared when the drag leaves this target.
    pub fn set_drop_operation(&mut self, operation: Option<DragOperation>) {
        self.cold_mut().drop_op_set = Some(operation);
    }

    /// In [`El::on_drop_hover`] (`true`), [`El::on_drop_move`], or
    /// [`El::on_drop_rejected_hover`] (`true`): set or clear the native [`DropDescription`]
    /// shown beneath the drag image on Windows (for example `"Copy to Documents"`). Cleared
    /// automatically when the drag leaves this target.
    pub fn set_drop_description(&mut self, description: Option<DropDescription>) {
        self.cold_mut().drop_desc_set = Some(description);
    }

    /// Completes or cancels a pending [`DragOperation::Ask`] drop or an open
    /// [`El::on_drop_offer`] drop identified by `id` (from [`Tx::drag_id`] or [`DropOffer::id`]).
    ///
    /// On Wayland v3+ and X11 XDND, the offer stays alive after the drop callback returns so the
    /// app can show an in-window Move/Copy/Cancel menu or perform one or more
    /// [`Tx::read_drop_format`] calls. Call `finish_drop` with `Some(op)` (for example
    /// `Some(DragOperation::Copy)` or `Some(DragOperation::Move)`) to commit the final action
    /// (`wl_data_offer.finish` + `destroy` / `XdndFinished` accepted), or `None` to cancel without
    /// finishing. Any still-in-flight [`Tx::read_drop_format`] for `id` is cancelled with
    /// [`DropReadError::Cancelled`]. Unresolved offers are cancelled automatically on window close
    /// or when the next drag enters. Calling this for a stale `id` is a no-op.
    pub fn finish_drop(&mut self, id: FileDragId, operation: Option<DragOperation>) {
        self.cold_mut().drop_finishes.push((id, operation));
    }
}
