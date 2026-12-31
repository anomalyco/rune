//! GStreamer `image-orientation` (`GST_TAG_IMAGE_ORIENTATION`) tag parsing into [`Orient`].
//!
//! Pure Rust (zero `unsafe`) so orientation mapping and display-size tests run on every platform.

use crate::native_surface::Orient;

/// Parses a GStreamer `GST_TAG_IMAGE_ORIENTATION` (`"image-orientation"`) tag value into Rune's
/// sampling-time [`Orient`] matrix.
///
/// GStreamer defines each tag value as the transformation that displays the stored buffer upright:
/// an optional horizontal mirror (`flip-`) followed by a clockwise rotation in degrees (`0`, `90`,
/// `180`, or `270`). Unknown or empty values return `None` so callers keep the current orientation.
pub(super) fn parse_image_orientation(value: &str) -> Option<Orient> {
    match value.trim() {
        "rotate-0" => Some(Orient::UP),
        "rotate-90" => Some(Orient::ROTATE_90_CW),
        "rotate-180" => Some(Orient::ROTATE_180),
        "rotate-270" => Some(Orient::ROTATE_270_CW),
        "flip-rotate-0" => Some(Orient::FLIP_H),
        "flip-rotate-90" => Some(Orient::TRANSVERSE),
        "flip-rotate-180" => Some(Orient::FLIP_V),
        "flip-rotate-270" => Some(Orient::TRANSPOSE),
        _ => None,
    }
}

/// Returns the upright `(width, height)` for a coded buffer of `(width, height)` under `orient`.
#[inline]
pub(super) const fn upright_size(width: u32, height: u32, orient: Orient) -> (u32, u32) {
    let [w, h] = orient.upright([width, height]);
    (w, h)
}
