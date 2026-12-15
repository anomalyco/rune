//! First-party reference-counted font byte handle (`FontBlob`) and face selector (`FontData`).
//!
//! `FontBlob` is a 24-byte `Arc`-backed byte slice with a monotonic non-zero 64-bit ID. It supports
//! zero-copy static slices (`&'static [u8]`), owned `Vec<u8>`, shared `Arc<[u8]>`, and OS
//! memory-mapped backings (`system_fonts::mmap`), and bridges to `parley::fontique::Blob<u8>` by
//! sharing the exact same `Arc` and ID with zero byte copies.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Start above `1 << 62` so first-party `FontBlob` IDs are always non-zero and can never collide
/// with `linebender_resource_handle::Blob::new` IDs (which start at `0`) during the Parley bridge.
static NEXT_BLOB_ID: AtomicU64 = AtomicU64::new(1u64 << 62);

#[inline]
fn next_blob_id() -> u64 {
    NEXT_BLOB_ID.fetch_add(1, Ordering::Relaxed)
}

struct StaticBytes(&'static [u8]);

impl AsRef<[u8]> for StaticBytes {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.0
    }
}

/// Shared, immutable font byte buffer with a stable monotonic identifier.
#[derive(Clone)]
pub struct FontBlob {
    data: Arc<dyn AsRef<[u8]> + Send + Sync>,
    id: u64,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FontBlob>() == 24);

impl FontBlob {
    /// Wraps an `Arc`-backed byte buffer with a fresh monotonic identifier.
    pub fn new(data: Arc<dyn AsRef<[u8]> + Send + Sync>) -> Self {
        Self { data, id: next_blob_id() }
    }

    /// Reconstructs a `FontBlob` from an existing backing `Arc` and non-zero identifier.
    ///
    /// First-party blobs allocate monotonic IDs in `[1 << 62, u64::MAX]` so they never collide
    /// with `linebender_resource_handle::Blob` IDs. Passing `id == 0` allocates a fresh monotonic
    /// ID so `FontBlob::id()` is always non-zero.
    #[inline]
    pub fn from_raw_parts(data: Arc<dyn AsRef<[u8]> + Send + Sync>, id: u64) -> Self {
        Self { data, id: if id == 0 { next_blob_id() } else { id } }
    }

    /// Splits the handle into its underlying backing `Arc` and identifier.
    #[inline]
    pub fn into_raw_parts(self) -> (Arc<dyn AsRef<[u8]> + Send + Sync>, u64) {
        (self.data, self.id)
    }

    /// Wraps a `&'static [u8]` slice with zero byte copies.
    pub fn from_static(bytes: &'static [u8]) -> Self {
        Self::new(Arc::new(StaticBytes(bytes)))
    }

    /// Wraps an owned `Vec<u8>` without copying its bytes.
    pub fn from_vec(bytes: Vec<u8>) -> Self {
        Self::new(Arc::new(bytes.into_boxed_slice()))
    }

    /// Wraps a shared `Arc<[u8]>` without copying its bytes.
    pub fn from_arc_slice(bytes: Arc<[u8]>) -> Self {
        Self::new(Arc::new(bytes))
    }

    /// Returns this blob's unique monotonic identifier.
    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Returns the underlying font bytes.
    #[inline]
    pub fn data(&self) -> &[u8] {
        self.data.as_ref().as_ref()
    }

    /// Returns the byte length of this font blob.
    #[inline]
    pub fn len(&self) -> usize {
        self.data().len()
    }

    /// Returns `true` when this blob contains zero bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.data().is_empty()
    }

    /// Returns the number of strong references sharing this blob's backing storage.
    #[inline]
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.data)
    }

    /// Creates a `parley::fontique::Blob<u8>` sharing the exact same backing `Arc` and ID with
    /// zero byte copies.
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn to_fontique(&self) -> parley::fontique::Blob<u8> {
        parley::fontique::Blob::from_raw_parts(Arc::clone(&self.data), self.id)
    }

    /// Converts into a `parley::fontique::Blob<u8>` sharing the exact same backing `Arc` and ID
    /// with zero byte copies.
    #[inline]
    pub(crate) fn into_fontique(self) -> parley::fontique::Blob<u8> {
        parley::fontique::Blob::from_raw_parts(self.data, self.id)
    }

    /// Wraps a `parley::fontique::Blob<u8>` sharing the exact same backing `Arc` and non-zero ID
    /// with zero byte copies (auto-allocating a fresh ID if the incoming blob carried `id == 0`).
    #[inline]
    pub(crate) fn from_fontique(blob: parley::fontique::Blob<u8>) -> Self {
        let (data, id) = blob.into_raw_parts();
        Self::from_raw_parts(data, id)
    }
}

impl AsRef<[u8]> for FontBlob {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.data()
    }
}

impl PartialEq for FontBlob {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for FontBlob {}

impl Hash for FontBlob {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl fmt::Debug for FontBlob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FontBlob")
            .field("id", &self.id)
            .field("len", &self.len())
            .finish()
    }
}

impl From<Vec<u8>> for FontBlob {
    #[inline]
    fn from(bytes: Vec<u8>) -> Self {
        Self::from_vec(bytes)
    }
}

impl From<Arc<[u8]>> for FontBlob {
    #[inline]
    fn from(bytes: Arc<[u8]>) -> Self {
        Self::from_arc_slice(bytes)
    }
}

impl From<&'static [u8]> for FontBlob {
    #[inline]
    fn from(bytes: &'static [u8]) -> Self {
        Self::from_static(bytes)
    }
}

impl From<FontBlob> for parley::fontique::Blob<u8> {
    #[inline]
    fn from(blob: FontBlob) -> Self {
        blob.into_fontique()
    }
}

impl From<parley::fontique::Blob<u8>> for FontBlob {
    #[inline]
    fn from(blob: parley::fontique::Blob<u8>) -> Self {
        Self::from_fontique(blob)
    }
}

/// Zero-overhead read adapter implemented for both [`FontBlob`] and `parley::fontique::Blob<u8>`
/// during the Parley shaping bridge.
pub(crate) trait BlobBytes {
    fn blob_id(&self) -> u64;
    fn blob_bytes(&self) -> &[u8];
}

impl BlobBytes for FontBlob {
    #[inline]
    fn blob_id(&self) -> u64 {
        self.id()
    }
    #[inline]
    fn blob_bytes(&self) -> &[u8] {
        self.data()
    }
}

impl BlobBytes for parley::fontique::Blob<u8> {
    #[inline]
    fn blob_id(&self) -> u64 {
        self.id()
    }
    #[inline]
    fn blob_bytes(&self) -> &[u8] {
        self.data()
    }
}

/// Identifies one SFNT face inside a [`FontBlob`] (single font or `.ttc` collection).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FontData {
    pub data: FontBlob,
    pub index: u32,
}

impl FontData {
    #[inline]
    pub fn new(data: FontBlob, index: u32) -> Self {
        Self { data, index }
    }
}