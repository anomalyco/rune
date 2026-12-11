//! Zero-copy Markdown source representations and verified-append stream identity.
//!
//! One-shot callers keep [`Markdown::new`]. Live streaming callers can avoid copying the entire
//! growing prefix on every frame either by passing a shared [`MarkdownSource`] (`Arc<str>` /
//! `Rc<str>`) or by borrowing `&str` directly via [`Markdown::for_stream`] / [`Markdown::borrowed`]
//! and [`Markdown::build_str`] / [`Markdown::render_str`] paired with an authoritative
//! [`StreamSourceKey`] (or managed automatically by [`AppendableSource`]).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use rune::El;

use super::super::{Kit, Markdown, MarkdownStyle};
#[cfg(test)]
use super::key::SOURCE_COPIED_BYTES;

/// Authoritative identity of a live streaming Markdown document for zero-copy verified-append
/// caching.
///
/// Keyed inside the parse cache by `(source_id, dialect, transform_id)` while validating
/// `(epoch, len)` against the cached slot:
/// - Matching `epoch` and identical `len` returns an `O(1)` exact cache hit.
/// - Matching `epoch` and strictly greater `len` skips full-prefix `starts_with` scans, hashes
///   and scans only `prev_len..len`, and extends the cached parse in place.
/// - Any `epoch` mismatch, shorter `len`, or inconsistent `len != src.len()` falls back cleanly
///   to exact content-compare / full parsing.
///
/// # Caller contract
/// - **One `StreamSourceKey` per view:** assign a distinct `source_id` to each mounted view or
///   pane so two views rendering different lengths of the same underlying buffer do not contend
///   for the same cache slot.
/// - **Append-only within an epoch:** within a single `(source_id, epoch)`, increasing `len`
///   asserts that `src[..prev_len]` is byte-for-byte identical to the previous source presented
///   for `(source_id, epoch)`. Advance `epoch` whenever any byte before the previous end is
///   rewritten, replaced, truncated, or refreshed from a snapshot.
/// - **Non-identity [`InputTransform`](super::super::InputTransform):** identity transforms stay
///   on the incremental verified-append fast path; any transform that emits edits falls back
///   cleanly to an exact full parse so cross-boundary edits remain bit-identical.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StreamSourceKey {
    /// Stable document / session-part identity separating concurrent or interleaved streams.
    pub source_id: u64,
    /// Monotonic revision epoch incremented on any non-append mutation (rewrite, truncation,
    /// reconnect snapshot, or reset).
    pub epoch: u64,
    /// Byte length of the presented UTF-8 source slice (`src.len()`).
    pub len: usize,
}

impl StreamSourceKey {
    /// Creates a verified-append identity for `(source_id, epoch, len)`.
    #[inline]
    pub const fn new(source_id: u64, epoch: u64, len: usize) -> Self {
        Self { source_id, epoch, len }
    }

    /// Returns a copy of this key with a different displayed byte length on the same
    /// `(source_id, epoch)` (for example when advancing an adaptive reveal slice).
    #[inline]
    pub const fn with_len(self, len: usize) -> Self {
        Self { len, ..self }
    }
}

/// Backing text for [`Markdown`].
///
/// [`Markdown::new`] stores [`Self::Owned`] for full backwards compatibility with one-shot
/// callers. Streaming callers can pass shared [`Arc<str>`] or [`Rc<str>`] via
/// [`Markdown::from_shared`] / [`Markdown::from_source`], or borrow `&str` with zero copy via
/// [`Markdown::for_stream`] + [`Markdown::build_str`] / [`Markdown::render_str`].
#[derive(Clone, Debug)]
pub enum MarkdownSource {
    Owned(String),
    Shared(Arc<str>),
    Local(Rc<str>),
}

impl MarkdownSource {
    #[inline]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Owned(s) => s.as_str(),
            Self::Shared(s) => s.as_ref(),
            Self::Local(s) => s.as_ref(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_str().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }
}

impl Default for MarkdownSource {
    #[inline]
    fn default() -> Self {
        Self::Owned(String::new())
    }
}

impl From<String> for MarkdownSource {
    #[inline]
    fn from(s: String) -> Self {
        Self::Owned(s)
    }
}

impl From<&str> for MarkdownSource {
    #[inline]
    fn from(s: &str) -> Self {
        Self::Owned(s.to_owned())
    }
}

impl From<Arc<str>> for MarkdownSource {
    #[inline]
    fn from(s: Arc<str>) -> Self {
        Self::Shared(s)
    }
}

impl From<Rc<str>> for MarkdownSource {
    #[inline]
    fn from(s: Rc<str>) -> Self {
        Self::Local(s)
    }
}

/// Authoritative append-only Markdown text buffer that tracks `(source_id, epoch, len)` proofs
/// automatically.
///
/// [`Self::append`] grows the backing buffer in place without re-copying the settled prefix on
/// every tick and preserves `epoch`, while [`Self::replace`], [`Self::truncate`], and
/// [`Self::clear`] advance `epoch` so the parse cache never reuses stale prefix state.
#[derive(Clone, Debug)]
pub struct AppendableSource {
    source_id: u64,
    epoch: u64,
    buf: String,
}

impl AppendableSource {
    /// Creates an empty append-only source buffer with `source_id`.
    #[inline]
    pub fn new(source_id: u64) -> Self {
        Self { source_id, epoch: 1, buf: String::new() }
    }

    /// Creates an append-only source buffer seeded with `initial`.
    #[inline]
    pub fn with_text(source_id: u64, initial: impl Into<String>) -> Self {
        Self { source_id, epoch: 1, buf: initial.into() }
    }

    /// Appends `delta` in place without advancing `epoch`.
    #[inline]
    pub fn append(&mut self, delta: &str) {
        self.buf.push_str(delta);
    }

    /// Replaces the entire text and advances `epoch` so cached prefix state is invalidated.
    #[inline]
    pub fn replace(&mut self, next: impl Into<String>) {
        self.epoch = self.epoch.wrapping_add(1);
        self.buf = next.into();
    }

    /// Truncates the buffer to at most `new_len` bytes (clamped to a UTF-8 boundary) and advances
    /// `epoch` when bytes were removed.
    #[inline]
    pub fn truncate(&mut self, new_len: usize) {
        if new_len < self.buf.len() {
            let cut = self.buf.floor_char_boundary(new_len);
            self.buf.truncate(cut);
            self.epoch = self.epoch.wrapping_add(1);
        }
    }

    /// Clears the buffer and advances `epoch` when it was non-empty.
    #[inline]
    pub fn clear(&mut self) {
        if !self.buf.is_empty() {
            self.buf.clear();
            self.epoch = self.epoch.wrapping_add(1);
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        self.buf.as_str()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    #[inline]
    pub const fn source_id(&self) -> u64 {
        self.source_id
    }

    #[inline]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Current verified-append key for the full buffer (`0..self.len()`).
    #[inline]
    pub fn stream_key(&self) -> StreamSourceKey {
        StreamSourceKey::new(self.source_id, self.epoch, self.buf.len())
    }

    /// Verified-append key for a shorter UTF-8 prefix (`0..byte_len`) of this buffer.
    #[inline]
    pub fn prefix_key(&self, byte_len: usize) -> StreamSourceKey {
        StreamSourceKey::new(self.source_id, self.epoch, byte_len.min(self.buf.len()))
    }
}

/// Append-only backing buffer shared by [`CopySourceSnap`] snapshots belonging to a single
/// `(source_id, epoch)`. Because bytes are only ever appended for a given epoch (epoch resets and
/// rewinds allocate a fresh backing), `&backing.buf[..snap_len]` stays immutable for every earlier
/// frame's `selection_copy` closure while growing in amortized `O(N)` total bytes.
pub(super) struct EpochBacking {
    pub(super) buf: String,
}

impl EpochBacking {
    #[inline]
    pub(super) fn from_str(src: &str) -> Rc<RefCell<Self>> {
        #[cfg(test)]
        SOURCE_COPIED_BYTES.with(|n| n.set(n.get() + src.len()));
        Rc::new(RefCell::new(Self { buf: src.to_owned() }))
    }

    #[inline]
    pub(super) fn push_delta(&mut self, delta: &str) {
        #[cfg(test)]
        let (old_len, old_cap) = (self.buf.len(), self.buf.capacity());
        self.buf.push_str(delta);
        #[cfg(test)]
        {
            // Count both the appended delta and any reallocation copy of the prior prefix so
            // complexity tests reflect real allocator memcpy work.
            let realloc = if self.buf.capacity() > old_cap { old_len } else { 0 };
            SOURCE_COPIED_BYTES.with(|n| n.set(n.get() + delta.len() + realloc));
        }
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.buf.capacity()
    }

    /// Releases excess backing-string capacity (> 25% slack) while idle without altering `0..len`.
    #[inline]
    pub(super) fn trim_slack(&mut self) {
        if self.buf.capacity() > self.buf.len() + self.buf.len() / 4 {
            self.buf.shrink_to_fit();
        }
    }
}

/// Immutable prefix view into an [`EpochBacking`] captured by `Markdown::copy_source` closures.
#[derive(Clone)]
pub(in crate::markdown) struct CopySourceSnap {
    backing: Rc<RefCell<EpochBacking>>,
    len: usize,
}

impl CopySourceSnap {
    #[inline]
    pub(super) fn new(backing: &Rc<RefCell<EpochBacking>>, len: usize) -> Self {
        Self { backing: Rc::clone(backing), len }
    }
}

/// Owner captured by [`El::selection_copy`] when [`Markdown::copy_source`] is enabled.
pub(in crate::markdown) enum CopySourceOwner {
    Source(MarkdownSource),
    Epoch(CopySourceSnap),
    Owned(String),
}

impl CopySourceOwner {
    #[inline]
    pub(in crate::markdown) fn with_str<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        match self {
            Self::Source(s) => f(s.as_str()),
            Self::Epoch(snap) => {
                let borrow = snap.backing.borrow();
                let end = snap.len.min(borrow.buf.len());
                f(&borrow.buf[..end])
            }
            Self::Owned(s) => f(s.as_str()),
        }
    }
}

impl Markdown {
    /// Creates a `Markdown` builder backed by a shared `Arc<str>` without copying the source.
    #[track_caller]
    pub fn from_shared(src: Arc<str>) -> Markdown {
        Self::from_source(MarkdownSource::Shared(src))
    }

    /// Creates a `Markdown` builder from a [`MarkdownSource`] (`String`, `Arc<str>`, or `Rc<str>`).
    #[track_caller]
    pub fn from_source(src: impl Into<MarkdownSource>) -> Markdown {
        let mut md = Markdown::new(String::new());
        md.src = src.into();
        md
    }

    /// Creates a zero-copy `Markdown` builder ready to borrow `&str` in [`Self::build_str`] or
    /// [`Self::render_str`] without allocating a `String` per frame.
    #[track_caller]
    pub fn borrowed() -> Markdown {
        Markdown::new(String::new())
    }

    /// Creates a zero-copy streaming `Markdown` builder bound to `key`, ready to borrow `&str` in
    /// [`Self::build_str`] or [`Self::render_str`].
    #[track_caller]
    pub fn for_stream(key: StreamSourceKey) -> Markdown {
        Markdown::borrowed().streaming(true).stream_key(key)
    }

    /// Attaches an authoritative [`StreamSourceKey`] so append-only ticks skip full-prefix
    /// `starts_with` scans and source copies in the parse cache.
    pub fn stream_key(mut self, key: StreamSourceKey) -> Self {
        self.stream_key = Some(key);
        self
    }

    /// Builds with `k` while borrowing `src` directly (zero `String` copy into the builder).
    #[track_caller]
    pub fn build_str(mut self, k: &Kit, src: &str) -> El {
        let style = self.style.take().unwrap_or_else(|| MarkdownStyle::from_kit(k));
        self.render_inner(&style, Some(src), std::panic::Location::caller())
    }

    /// Builds with `style` while borrowing `src` directly (zero `String` copy into the builder).
    #[track_caller]
    pub fn render_str(self, style: &MarkdownStyle, src: &str) -> El {
        self.render_inner(style, Some(src), std::panic::Location::caller())
    }
}
