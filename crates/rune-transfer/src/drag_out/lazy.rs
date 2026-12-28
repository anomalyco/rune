#![forbid(unsafe_code)]

//! Lazy, bounded custom MIME producers carried by [`super::DragItem`].
//!
//! Unlike [`super::PromisedFile`] (which writes a new file at a drop destination), a
//! [`LazyDragData`] producer serializes an arbitrary custom MIME payload (such as `text/uri-list`
//! or `x-special/gnome-copied-files`) on demand when a receiving app requests that format.

use std::io::{self, Write};
use std::sync::Arc;

use super::{DragDataError, DragItem, MAX_CUSTOM_DATA_BYTES, MAX_CUSTOM_DATA_ENTRIES, valid_mime};

type StreamFn = Arc<dyn Fn(&mut dyn Write) -> io::Result<()> + Send + Sync>;
type ErrorFn = Arc<dyn Fn(&io::Error) + Send + Sync>;

/// A lazy, bounded custom MIME producer attached to a [`DragItem`].
///
/// On Linux (Wayland and X11), the MIME name is advertised immediately and the producer runs off
/// the UI thread only when a drop target requests that format, streaming through a bounded chunk
/// buffer with backpressure (a non-blocking pipe on Wayland, or direct / `INCR` selection chunks
/// on X11). Each request—including a hover peek followed by a drop—re-invokes the producer so no
/// serialized buffer stays cached across the drag. A drag cancelled before any request never runs
/// the producer.
///
/// On macOS, Windows, and iOS, lazy entries are materialized eagerly at drag start within the
/// shared [`MAX_CUSTOM_DATA_BYTES`] budget; entries that fail or exceed their limit are omitted
/// and reported to [`Self::on_error`].
///
/// ```
/// # use rune_transfer::{DragItem, LazyDragData};
/// let producer = LazyDragData::new(|out| out.write_all(b"file:///tmp/a.txt\r\n"))
///     .max_bytes(4096);
/// let item = DragItem::new().lazy_data("text/uri-list", producer);
/// assert!(item.has_custom_mime("text/uri-list"));
/// assert_eq!(item.data_for("text/uri-list"), None);
/// ```
#[derive(Clone)]
pub struct LazyDragData {
    produce: StreamFn,
    on_error: Option<ErrorFn>,
    max_bytes: usize,
}

impl std::fmt::Debug for LazyDragData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyDragData")
            .field("max_bytes", &self.max_bytes)
            .field("has_on_error", &self.on_error.is_some())
            .finish_non_exhaustive()
    }
}

impl PartialEq for LazyDragData {
    fn eq(&self, other: &Self) -> bool {
        self.max_bytes == other.max_bytes
            && Arc::ptr_eq(&self.produce, &other.produce)
            && match (&self.on_error, &other.on_error) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

impl Eq for LazyDragData {}

impl LazyDragData {
    /// Creates a streaming producer that writes its MIME payload into the supplied bounded sink.
    ///
    /// The producer may be called concurrently or repeatedly (for example, once during hover and
    /// again after drop). It defaults to a [`MAX_CUSTOM_DATA_BYTES`] per-transfer cap.
    #[inline]
    pub fn new(produce: impl Fn(&mut dyn Write) -> io::Result<()> + Send + Sync + 'static) -> Self {
        Self::from_arc(Arc::new(produce))
    }

    fn from_arc(produce: StreamFn) -> Self {
        Self {
            produce,
            on_error: None,
            max_bytes: MAX_CUSTOM_DATA_BYTES,
        }
    }

    /// Creates a lazy producer from a closure returning an owned byte buffer on demand.
    pub fn bytes(produce: impl Fn() -> io::Result<Vec<u8>> + Send + Sync + 'static) -> Self {
        Self::new(move |out| {
            let bytes = produce()?;
            out.write_all(&bytes)
        })
    }

    /// Tightens the per-transfer byte limit for this producer, clamped to
    /// [`MAX_CUSTOM_DATA_BYTES`].
    pub fn max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes.min(MAX_CUSTOM_DATA_BYTES);
        self
    }

    /// Registers a callback invoked when a transfer fails because the producer returned an error,
    /// panicked, exceeded its byte limit, timed out, or hit an I/O error.
    ///
    /// Not invoked on drag cancellation or when the receiving peer disconnects early (for example
    /// after closing a hover-preview pipe). The callback may run on a background worker thread.
    pub fn on_error(mut self, f: impl Fn(&io::Error) + Send + Sync + 'static) -> Self {
        self.on_error = Some(Arc::new(f));
        self
    }

    /// Effective per-transfer byte limit (at most [`MAX_CUSTOM_DATA_BYTES`]).
    #[inline]
    pub fn byte_limit(&self) -> usize {
        self.max_bytes
    }

    /// Invokes the producer against `out`, converting any panic into an [`io::Error`].
    #[doc(hidden)]
    pub fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.produce)(out))) {
            Ok(res) => res,
            Err(_) => Err(io::Error::other("lazy drag MIME producer panicked")),
        }
    }

    /// Delivers `err` to the optional [`Self::on_error`] callback, containing any panic.
    #[doc(hidden)]
    pub fn report_error(&self, err: &io::Error) {
        if let Some(cb) = &self.on_error
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(err))).is_err()
        {
            eprintln!("rune: lazy drag MIME error callback panicked");
        }
    }

    /// Materializes the payload into memory up to `limit.min(self.max_bytes)`, reporting failures
    /// via [`Self::on_error`] and returning `None` rather than truncated output.
    #[doc(hidden)]
    pub fn materialize_bounded(&self, limit: usize) -> Option<Arc<[u8]>> {
        let cap = self.max_bytes.min(limit);
        let mut sink = BoundedVecWriter { buf: Vec::new(), limit: cap, overflowed: false };
        let res = self.write_to(&mut sink);
        if sink.overflowed {
            self.report_error(&too_large_error(cap));
            return None;
        }
        match res {
            Ok(()) => Some(Arc::from(sink.buf)),
            Err(err) => {
                self.report_error(&err);
                None
            }
        }
    }
}

#[cold]
#[inline(never)]
fn too_large_error(limit: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        format!("lazy drag MIME payload exceeded {limit}-byte limit"),
    )
}

struct BoundedVecWriter {
    buf: Vec<u8>,
    limit: usize,
    overflowed: bool,
}

impl Write for BoundedVecWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.overflowed {
            return Err(too_large_error(self.limit));
        }
        if !self.buf.len().checked_add(data.len()).is_some_and(|n| n <= self.limit) {
            self.overflowed = true;
            return Err(too_large_error(self.limit));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.overflowed {
            Err(too_large_error(self.limit))
        } else {
            Ok(())
        }
    }
}

/// Stored custom MIME entry on a [`DragItem`].
#[derive(Clone, Debug, PartialEq)]
pub(super) enum CustomData {
    Eager(Arc<[u8]>),
    Lazy(LazyDragData),
}

impl CustomData {
    #[inline]
    pub(super) fn eager_len(&self) -> usize {
        match self {
            Self::Eager(bytes) => bytes.len(),
            Self::Lazy(_) => 0,
        }
    }
}

/// Borrowed view of one custom MIME entry on a [`DragItem`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CustomDataRef<'a> {
    Eager(&'a [u8]),
    Lazy(&'a LazyDragData),
}

/// Exact-size iterator over only the eager custom MIME entries of a [`DragItem`].
pub(super) struct EagerCustomIter<'a> {
    inner: std::slice::Iter<'a, (String, CustomData)>,
    remaining: usize,
}

impl<'a> EagerCustomIter<'a> {
    pub(super) fn new(entries: &'a [(String, CustomData)]) -> Self {
        let remaining = entries.iter().filter(|(_, d)| matches!(d, CustomData::Eager(_))).count();
        Self { inner: entries.iter(), remaining }
    }
}

impl<'a> Iterator for EagerCustomIter<'a> {
    type Item = (&'a str, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        for (mime, data) in self.inner.by_ref() {
            if let CustomData::Eager(bytes) = data {
                self.remaining -= 1;
                return Some((mime.as_str(), bytes.as_ref()));
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for EagerCustomIter<'_> {}

impl DragItem {
    /// Attach a lazy, streaming producer under a custom MIME type, sharing insertion order and the
    /// [`MAX_CUSTOM_DATA_ENTRIES`] limit with [`Self::data`].
    ///
    /// Repeating a MIME type replaces any prior eager or lazy entry in place without moving it.
    /// Invalid MIME names and entries past [`MAX_CUSTOM_DATA_ENTRIES`] are ignored; use
    /// [`Self::try_insert_lazy_data`] to detect rejections, or [`Self::lazy_data`] to attach a
    /// configured [`LazyDragData`] with [`LazyDragData::max_bytes`] or
    /// [`LazyDragData::on_error`].
    pub fn data_lazy(
        self,
        mime: impl Into<String>,
        produce: impl Fn(&mut dyn Write) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.lazy_data(mime, LazyDragData::new(produce))
    }

    /// Attach a configured [`LazyDragData`] producer under a custom MIME type.
    ///
    /// Invalid MIME names and entries past [`MAX_CUSTOM_DATA_ENTRIES`] are ignored; use
    /// [`Self::try_insert_lazy_data`] to detect rejections.
    pub fn lazy_data(mut self, mime: impl Into<String>, data: LazyDragData) -> Self {
        self.try_insert_lazy_data(mime, data).ok();
        self
    }

    /// Checked alternative to [`Self::lazy_data`] that inserts or replaces a lazy custom MIME
    /// producer in place and reports [`DragDataError::InvalidMime`] or
    /// [`DragDataError::TooManyEntries`] without modifying `self`.
    ///
    /// Lazy entries share [`MAX_CUSTOM_DATA_ENTRIES`] with eager entries, and replacing an
    /// existing eager entry releases its bytes from the eager [`MAX_CUSTOM_DATA_BYTES`] budget.
    /// Each lazy transfer is instead bounded by [`LazyDragData::byte_limit`] when requested.
    pub fn try_insert_lazy_data(
        &mut self,
        mime: impl Into<String>,
        data: LazyDragData,
    ) -> Result<(), DragDataError> {
        let mime = mime.into();
        if !valid_mime(&mime) {
            return Err(DragDataError::InvalidMime);
        }
        self.try_insert_lazy_data_owned(mime, data)
    }

    fn try_insert_lazy_data_owned(
        &mut self,
        mime: String,
        data: LazyDragData,
    ) -> Result<(), DragDataError> {
        if let Some((_, existing)) = self.custom.iter_mut().find(|(m, _)| m == &mime) {
            *existing = CustomData::Lazy(data);
            return Ok(());
        }
        if self.custom.len() >= MAX_CUSTOM_DATA_ENTRIES {
            return Err(DragDataError::TooManyEntries { limit: MAX_CUSTOM_DATA_ENTRIES });
        }
        self.custom.push((mime, CustomData::Lazy(data)));
        Ok(())
    }

    /// Whether an eager or lazy custom entry is attached for `mime`. Never invokes a producer.
    pub fn has_custom_mime(&self, mime: &str) -> bool {
        self.custom.iter().any(|(m, _)| m == mime)
    }

    /// All custom MIME names (eager and lazy) in insertion order. Never invokes a producer.
    pub fn custom_mimes(&self) -> impl ExactSizeIterator<Item = &str> {
        self.custom.iter().map(|(m, _)| m.as_str())
    }

    /// The lazy producer attached for `mime`, if any. Returns `None` for eager or absent entries.
    pub fn lazy_data_for(&self, mime: &str) -> Option<&LazyDragData> {
        self.custom.iter().find_map(|(m, d)| match d {
            CustomData::Lazy(lazy) if m == mime => Some(lazy),
            _ => None,
        })
    }

    /// All custom MIME entries (eager and lazy) in insertion order without invoking producers.
    #[doc(hidden)]
    pub fn custom_entries(&self) -> impl ExactSizeIterator<Item = (&str, CustomDataRef<'_>)> {
        self.custom.iter().map(|(m, d)| {
            let entry = match d {
                CustomData::Eager(bytes) => CustomDataRef::Eager(bytes.as_ref()),
                CustomData::Lazy(lazy) => CustomDataRef::Lazy(lazy),
            };
            (m.as_str(), entry)
        })
    }

    /// Resolves all custom MIME entries in insertion order for platforms that populate drag
    /// payloads eagerly at drag start (macOS, Windows, iOS).
    ///
    /// Eager entries are cloned via `Arc` without copying; lazy entries are bounded by both their
    /// own [`LazyDragData::byte_limit`] and the remaining shared [`MAX_CUSTOM_DATA_BYTES`] budget.
    /// Failed or oversized lazy entries invoke [`LazyDragData::on_error`] and are omitted.
    #[doc(hidden)]
    pub fn materialize_custom_data(&self) -> Vec<(&str, Arc<[u8]>)> {
        let mut used: usize = self.custom.iter().map(|(_, d)| d.eager_len()).sum();
        let mut out = Vec::with_capacity(self.custom.len());
        for (mime, entry) in &self.custom {
            match entry {
                CustomData::Eager(bytes) => out.push((mime.as_str(), Arc::clone(bytes))),
                CustomData::Lazy(lazy) => {
                    let remaining = MAX_CUSTOM_DATA_BYTES.saturating_sub(used);
                    if let Some(bytes) = lazy.materialize_bounded(remaining) {
                        used = used.saturating_add(bytes.len());
                        out.push((mime.as_str(), bytes));
                    }
                }
            }
        }
        out
    }
}
