//! Purgeable GPU texture state control (`MTLPurgeableState` on Apple Metal).
//!
//! Works directly on Rune's native Metal backend (`direct_metal`), returning `None` / `false` on
//! backends without purgeable texture storage (D3D12, Vulkan, WebGPU, Noop).

/// Purgeability state of a GPU texture on backends that support discardable memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PurgeableState {
    /// Query the current purgeable state without changing it.
    KeepCurrent,
    /// Backing storage is pinned resident and may be sampled or written.
    NonVolatile,
    /// Backing storage may be reclaimed by the OS under memory pressure, lowering `phys_footprint`.
    Volatile,
    /// Backing storage is discarded immediately and holds undefined contents until recreated.
    Empty,
}

impl PurgeableState {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    pub(crate) const fn from_mtl_raw(raw: usize) -> Self {
        match raw {
            1 => Self::KeepCurrent,
            2 => Self::NonVolatile,
            3 => Self::Volatile,
            4 => Self::Empty,
            _ => Self::NonVolatile,
        }
    }

    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    pub(crate) const fn to_mtl(self) -> rune_objc::metal::MTLPurgeableState {
        match self {
            Self::KeepCurrent => rune_objc::metal::MTLPurgeableState::KeepCurrent,
            Self::NonVolatile => rune_objc::metal::MTLPurgeableState::NonVolatile,
            Self::Volatile => rune_objc::metal::MTLPurgeableState::Volatile,
            Self::Empty => rune_objc::metal::MTLPurgeableState::Empty,
        }
    }

    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    pub(crate) const fn from_mtl(raw: rune_objc::metal::MTLPurgeableState) -> Self {
        Self::from_mtl_raw(raw.0)
    }
}

/// Applies `-[MTLResource setPurgeableState:]` to `texture` on Apple Metal, returning the
/// texture's previous [`PurgeableState`], or `None` on backends without purgeable textures.
///
/// When promoting a volatile texture back to [`PurgeableState::NonVolatile`], a returned previous
/// state of [`PurgeableState::Empty`] means the OS reclaimed its backing pages and the caller must
/// discard and reload the texture before sampling it.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn set_texture_purgeable(
    texture: &crate::Texture,
    state: PurgeableState,
) -> Option<PurgeableState> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        crate::metal::set_texture_purgeable(texture, state)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        None
    }
}

/// Whether `device` supports purgeable GPU textures via [`set_texture_purgeable`].
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn supports_purgeable_textures(device: &crate::Device) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        crate::metal::device_identity(device).is_some()
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        false
    }
}