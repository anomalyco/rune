use super::{SystemAccent, color_from_srgb_rgba8};
use crate::Color;

#[cfg(target_os = "android")]
static CURRENT: super::AccentSlot = super::AccentSlot::new();

#[cfg(target_os = "android")]
#[doc(hidden)] pub fn current() -> SystemAccent {
    CURRENT.current()
}

#[cfg(target_os = "android")]
#[doc(hidden)] pub fn set_current(accent: SystemAccent) {
    CURRENT.set(accent);
}

/// Converts an Android packed sRGB `ARGB` integer (`0xAARRGGBB`, from `TypedArray.getColor` /
/// `android.graphics.Color`) into a linear sRGB Rune [`Color`] with straight alpha.
#[doc(hidden)] pub fn color_from_argb(argb: u32) -> Color {
    let a = ((argb >> 24) & 0xff) as u8;
    let r = ((argb >> 16) & 0xff) as u8;
    let g = ((argb >> 8) & 0xff) as u8;
    let b = (argb & 0xff) as u8;
    color_from_srgb_rgba8(r, g, b, a)
}

/// Builds an Android [`SystemAccent`] from optional packed `0xAARRGGBB` theme readings for
/// `android.R.attr.colorAccent` and `android.R.attr.textColorHighlight`.
#[doc(hidden)] pub fn android_accent_from_argb(
    accent_argb: Option<u32>,
    selection_argb: Option<u32>,
) -> SystemAccent {
    let base = match accent_argb {
        Some(argb) => {
            let c = color_from_argb(argb);
            SystemAccent::new(c, c)
        }
        None => SystemAccent::DEFAULT,
    };
    match selection_argb {
        Some(argb) => {
            let sel = color_from_argb(argb);
            base.with_selection(sel, sel)
        }
        None => base,
    }
}
