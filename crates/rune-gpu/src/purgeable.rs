//! Purgeable GPU texture state control (`MTLPurgeableState` on Apple Metal).
//!
//! Works uniformly on both Rune's native Metal backend (`metal-backend`) and `wgpu`'s Metal
//! backend (`wgpu-hal/metal`), returning `None` / `false` on backends without purgeable texture
//! storage (D3D12, Vulkan, GLES, WebGPU, WebGL2).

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
    #[cfg(all(target_vendor = "apple", feature = "wgpu-metal-fallback"))]
    pub(crate) const fn to_mtl_raw(self) -> usize {
        match self {
            Self::KeepCurrent => 1,
            Self::NonVolatile => 2,
            Self::Volatile => 3,
            Self::Empty => 4,
        }
    }

    #[cfg(all(target_vendor = "apple", any(feature = "metal-backend", feature = "wgpu-metal-fallback")))]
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
    pub(crate) const fn to_mtl(self) -> objc2_metal::MTLPurgeableState {
        match self {
            Self::KeepCurrent => objc2_metal::MTLPurgeableState::KeepCurrent,
            Self::NonVolatile => objc2_metal::MTLPurgeableState::NonVolatile,
            Self::Volatile => objc2_metal::MTLPurgeableState::Volatile,
            Self::Empty => objc2_metal::MTLPurgeableState::Empty,
        }
    }

    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    pub(crate) const fn from_mtl(raw: objc2_metal::MTLPurgeableState) -> Self {
        Self::from_mtl_raw(raw.0)
    }
}

/// Applies `-[MTLResource setPurgeableState:]` to `texture` on Apple Metal backends, returning
/// the texture's previous [`PurgeableState`], or `None` on backends without purgeable textures.
///
/// When promoting a volatile texture back to [`PurgeableState::NonVolatile`], a returned previous
/// state of [`PurgeableState::Empty`] means the OS reclaimed its backing pages and the caller must
/// discard and reload the texture before sampling it.
#[cfg_attr(not(all(target_vendor = "apple", any(feature = "metal-backend", feature = "wgpu-metal-fallback"))), allow(unused_variables))]
#[allow(unsafe_code)]
pub fn set_texture_purgeable(
    texture: &crate::Texture,
    state: PurgeableState,
) -> Option<PurgeableState> {
    #[cfg(target_vendor = "apple")]
    {
        #[cfg(feature = "metal-backend")]
        if let Some(prev) = crate::metal::set_texture_purgeable(texture, state) {
            return Some(prev);
        }
        #[cfg(feature = "wgpu-metal-fallback")]
        // SAFETY: `as_hal::<Metal>` borrows the live `wgpu-hal` Metal texture wrapper without
        // mutating `wgpu` ownership invariants; its `raw_handle()` is a live `MTLTexture` object
        // conforming to `MTLResource`, and `setPurgeableState:` takes/returns `NSUInteger`.
        if let Some(hal) = unsafe { texture.as_hal::<wgpu::hal::api::Metal>() } {
            // SAFETY: `hal.raw_handle()` is a live Objective-C `MTLTexture` object.
            let raw_obj: &objc2::runtime::AnyObject = unsafe {
                &*std::ptr::from_ref(hal.raw_handle()).cast::<objc2::runtime::AnyObject>()
            };
            // SAFETY: `MTLTexture` conforms to `MTLResource` and implements `setPurgeableState:`.
            let prev: usize =
                unsafe { objc2::msg_send![raw_obj, setPurgeableState: state.to_mtl_raw()] };
            return Some(PurgeableState::from_mtl_raw(prev));
        }
    }
    None
}

/// Whether `device` supports purgeable GPU textures via [`set_texture_purgeable`].
#[cfg_attr(not(all(target_vendor = "apple", any(feature = "metal-backend", feature = "wgpu-metal-fallback"))), allow(unused_variables))]
#[allow(unsafe_code)]
pub fn supports_purgeable_textures(device: &crate::Device) -> bool {
    #[cfg(target_vendor = "apple")]
    {
        #[cfg(feature = "metal-backend")]
        if crate::metal::device_identity(device).is_some() {
            return true;
        }
        #[cfg(feature = "wgpu-metal-fallback")]
        // SAFETY: read-only check for wgpu's Metal HAL backend on Apple targets.
        return unsafe { device.as_hal::<wgpu::hal::api::Metal>() }.is_some();
        #[cfg(not(feature = "wgpu-metal-fallback"))]
        return false;
    }
    #[cfg(not(target_vendor = "apple"))]
    false
}