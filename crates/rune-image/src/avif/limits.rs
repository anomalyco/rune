//! Pre-decode ISO-BMFF and AV1 header validation so oversized or malformed AVIF inputs fail
//! before the native decoder or the browser allocates raster buffers.

#[cfg(test)]
pub(super) use crate::header::bmff::ALPHA_AUX_URN;
#[cfg(any(
    test,
    all(
        feature = "avif",
        not(any(
            target_arch = "arm",
            all(target_arch = "wasm32", target_os = "unknown")
        ))
    )
))]
pub(super) use crate::header::bmff::avif_inspect_with as inspect_with;
pub(super) use crate::header::bmff::{
    avif_dimensions_with_limits as dimensions_with, avif_too_large as too_large,
};
#[cfg(test)]
use crate::{ImageError, ImageLimits};

#[cfg(test)]
pub(super) fn check(bytes: &[u8]) -> Result<(), ImageError> {
    check_with(bytes, ImageLimits::new())
}

#[cfg(test)]
pub(super) fn check_with(bytes: &[u8], limits: ImageLimits) -> Result<(), ImageError> {
    crate::header::bmff::avif_inspect_with_dims(bytes, limits).map(|_| ())
}

#[cfg(test)]
pub(super) fn inspect(bytes: &[u8]) -> Result<Option<&[u8]>, ImageError> {
    inspect_with(bytes, ImageLimits::new())
}
