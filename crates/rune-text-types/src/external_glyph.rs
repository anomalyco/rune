//! Pure-POD types for externally shaped, positioned glyph runs shared by `rune-el`, `rune-text`,
//! and `rune-runtime-paint` without pulling font parsing or rasterization into `rune-el`.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic ID counter for [`ExternalFont`], placed in the `1 << 63` half of `u64` so it never
/// collides with `FontBlob`'s `1 << 62` namespace when converted via `from_raw_parts`.
static NEXT_EXTERNAL_FONT_ID: AtomicU64 = AtomicU64::new(1u64 << 63);

struct StaticBytes(&'static [u8]);

impl AsRef<[u8]> for StaticBytes {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.0
    }
}

/// One pre-shaped glyph ID and its baseline pen position, for externally shaped glyph runs
/// (such as HarfBuzz, HarfRust, or `SkTextBlob`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExternalGlyph {
    /// Font-local glyph ID.
    pub glyph_id: u16,
    /// Baseline pen position `[x, y]` relative to the run's origin (in device pixels for
    /// `TextSystem::glyphs_for_external_run`, or in element-local points for `GlyphRun` unless
    /// `GlyphRun::device_pixels(true)` is set).
    pub pos: [f32; 2],
}

/// Shared, immutable SFNT font byte handle (`.ttf`, `.otf`, or `.ttc`) with a stable monotonic
/// 64-bit identifier for glyph-atlas caching across frames.
///
/// Reuse the same [`ExternalFont`] across frames so its [`Self::id`] stays constant and hits the
/// glyph atlas cache without re-rasterizing.
#[derive(Clone)]
pub struct ExternalFont {
    data: Arc<dyn AsRef<[u8]> + Send + Sync>,
    id: u64,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ExternalFont>() == 24);

impl ExternalFont {
    /// Wraps an `Arc`-backed byte buffer with a fresh monotonic identifier.
    pub fn new(data: Arc<dyn AsRef<[u8]> + Send + Sync>) -> Self {
        Self { data, id: NEXT_EXTERNAL_FONT_ID.fetch_add(1, Ordering::Relaxed) }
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

    /// Reconstructs an [`ExternalFont`] from an existing backing `Arc` and non-zero identifier
    /// (for example from `FontBlob::into_raw_parts`). Passing `id == 0` allocates a fresh ID.
    #[inline]
    pub fn from_raw_parts(data: Arc<dyn AsRef<[u8]> + Send + Sync>, id: u64) -> Self {
        let id = if id == 0 {
            NEXT_EXTERNAL_FONT_ID.fetch_add(1, Ordering::Relaxed)
        } else {
            id
        };
        Self { data, id }
    }

    /// Splits this handle into its backing `Arc` and stable identifier.
    #[inline]
    pub fn into_raw_parts(self) -> (Arc<dyn AsRef<[u8]> + Send + Sync>, u64) {
        (self.data, self.id)
    }

    /// Stable non-zero identifier used to key the glyph atlas cache.
    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Raw SFNT font bytes.
    #[inline]
    pub fn data(&self) -> &[u8] {
        (*self.data).as_ref()
    }

    /// Byte length of the font buffer.
    #[inline]
    pub fn len(&self) -> usize {
        self.data().len()
    }

    /// Returns `true` when the font buffer is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.data().is_empty()
    }
}

impl PartialEq for ExternalFont {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for ExternalFont {}

impl Hash for ExternalFont {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl fmt::Debug for ExternalFont {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalFont").field("id", &self.id).field("len", &self.len()).finish()
    }
}

impl From<&'static [u8]> for ExternalFont {
    fn from(bytes: &'static [u8]) -> Self {
        Self::from_static(bytes)
    }
}

impl From<Vec<u8>> for ExternalFont {
    fn from(bytes: Vec<u8>) -> Self {
        Self::from_vec(bytes)
    }
}

impl From<Arc<[u8]>> for ExternalFont {
    fn from(bytes: Arc<[u8]>) -> Self {
        Self::from_arc_slice(bytes)
    }
}
