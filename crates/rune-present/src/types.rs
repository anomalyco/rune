//! Core frame-identifier type shared by [`crate::timing`] correlation records.

/// Monotonic identifier assigned to each frame sampled by a presenter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameId(pub u64);

impl FrameId {
    /// Returns the next sequential frame identifier.
    #[inline]
    pub const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}
