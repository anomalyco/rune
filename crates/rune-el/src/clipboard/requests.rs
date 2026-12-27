//! Outbound general clipboard read request types drained by custom and headless
//! [`Runtime`](crate::Runtime) hosts.

/// Which clipboard or Linux primary-selection read a handler requested through [`Tx`](crate::Tx).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClipboardReadKind {
    /// Rich clipboard content read queued by [`Tx::read_clipboard`](crate::Tx::read_clipboard) or
    /// [`Tx::read_clipboard_erased`](crate::Tx::read_clipboard_erased).
    ///
    /// Settle with [`Runtime::complete_clipboard_read`](crate::Runtime::complete_clipboard_read)
    /// (or [`Runtime::complete_clipboard_read_empty`](crate::Runtime::complete_clipboard_read_empty)).
    Content,
    /// Offered MIME format list read queued by
    /// [`Tx::clipboard_formats`](crate::Tx::clipboard_formats) or
    /// [`Tx::clipboard_formats_erased`](crate::Tx::clipboard_formats_erased).
    ///
    /// Settle with
    /// [`Runtime::complete_clipboard_formats`](crate::Runtime::complete_clipboard_formats) (or
    /// [`Runtime::complete_clipboard_read_empty`](crate::Runtime::complete_clipboard_read_empty)).
    Formats,
    /// Typed raw-bytes clipboard read queued by
    /// [`Tx::read_clipboard_format`](crate::Tx::read_clipboard_format) or
    /// [`Tx::read_clipboard_format_erased`](crate::Tx::read_clipboard_format_erased).
    ///
    /// Settle with
    /// [`Runtime::complete_clipboard_format_read`](crate::Runtime::complete_clipboard_format_read)
    /// (or [`Runtime::complete_clipboard_read_empty`](crate::Runtime::complete_clipboard_read_empty)).
    Format {
        /// Requested MIME type string (for example `"text/plain"` or `"application/x-my-app"`).
        mime: String,
    },
    /// Linux primary-selection plain-text read queued by
    /// [`Tx::read_primary_selection`](crate::Tx::read_primary_selection) or
    /// [`Tx::read_primary_selection_erased`](crate::Tx::read_primary_selection_erased).
    ///
    /// Settle with
    /// [`Runtime::complete_primary_selection_read`](crate::Runtime::complete_primary_selection_read)
    /// (or [`Runtime::complete_clipboard_read_empty`](crate::Runtime::complete_clipboard_read_empty)).
    PrimarySelection,
    /// Linux primary-selection raw-bytes read queued by
    /// [`Tx::read_primary_selection_format`](crate::Tx::read_primary_selection_format) or
    /// [`Tx::read_primary_selection_format_erased`](crate::Tx::read_primary_selection_format_erased).
    ///
    /// Settle with
    /// [`Runtime::complete_clipboard_format_read`](crate::Runtime::complete_clipboard_format_read)
    /// (or [`Runtime::complete_clipboard_read_empty`](crate::Runtime::complete_clipboard_read_empty)).
    PrimarySelectionFormat {
        /// Requested MIME type string (for example `"text/plain;charset=utf-8"`).
        mime: String,
    },
    /// macOS shared Find pasteboard (`NSPasteboardNameFind`) plain-text read queued by
    /// [`Tx::read_find`](crate::Tx::read_find) or
    /// [`Tx::read_find_erased`](crate::Tx::read_find_erased).
    ///
    /// Settle with [`Runtime::complete_find_read`](crate::Runtime::complete_find_read) (or
    /// [`Runtime::complete_clipboard_read_empty`](crate::Runtime::complete_clipboard_read_empty)).
    Find,
}

/// One outbound clipboard or Linux primary-selection read request queued by a handler on
/// [`Tx`](crate::Tx).
///
/// Custom and headless hosts drain queued requests in FIFO order with
/// [`Runtime::take_clipboard_read_requests`](crate::Runtime::take_clipboard_read_requests) and
/// resolve each `id` with the matching `complete_*` method on [`Runtime`](crate::Runtime) (or
/// [`Runtime::complete_clipboard_read_empty`](crate::Runtime::complete_clipboard_read_empty) when
/// unavailable or denied).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ClipboardReadRequest {
    /// Monotonic identifier passed back to the matching `Runtime::complete_*` method.
    pub id: u64,
    /// Which clipboard read operation and optional MIME type was requested.
    pub kind: ClipboardReadKind,
    /// Optional per-read byte limit, idle timeout, and cancellation handle supplied to
    /// [`Tx::read_clipboard_format_with`](crate::Tx::read_clipboard_format_with) or
    /// [`Tx::read_primary_selection_format_with`](crate::Tx::read_primary_selection_format_with).
    pub options: Option<crate::ClipboardReadOptions>,
}

impl ClipboardReadRequest {
    #[doc(hidden)]
    pub fn from_parts(id: u64, kind: ClipboardReadKind) -> Self {
        Self { id, kind, options: None }
    }

    #[doc(hidden)]
    pub fn from_parts_with(id: u64, kind: ClipboardReadKind, options: Option<crate::ClipboardReadOptions>) -> Self {
        Self { id, kind, options }
    }
}
