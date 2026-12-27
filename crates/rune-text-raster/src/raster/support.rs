//! Which [`FontSmoothing`](crate::FontSmoothing) modes this machine draws as named: forwards
//! outline-shader and dual-source blending state into `rune_text_types::raster`.

use rune_paint::atlas::dual_source_state;
pub use rune_text_types::raster::SmoothingSupport;

use crate::outline::Support as Outlines;

/// Installs the dual-source blending query callback that `rune_text_types::raster` reads inside
/// [`FontSmoothing::support`](crate::FontSmoothing::support). Safe and idempotent.
pub fn install_raster_type_hooks() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        rune_text_types::raster::register_dual_source_hook(dual_source_state);
        rune_text_types::raster::register_system_smoothing_hook(super::subpixel::system_font_smoothing);
    });
}

#[doc(hidden)]
#[inline]
pub fn note_dual_source(yes: bool) {
    install_raster_type_hooks();
    rune_paint::atlas::note_dual_source(yes);
}

#[doc(hidden)]
#[inline]
pub fn with_dual_source_for_test<R>(yes: bool, f: impl FnOnce() -> R) -> R {
    install_raster_type_hooks();
    rune_paint::atlas::with_dual_source_for_test(yes, f)
}

/// Whether subpixel text can draw: outline mask fills are backed (`Drawn` or CPU `MasksOnly`)
/// and dual-source blending is supported.
pub fn lcd_ok(outlines: Outlines) -> bool {
    let dual = dual_source_state() == Some(true);
    outlines.queues_fills() && dual
}

/// Records what a GPU renderer can do with outlines, for `FontSmoothing::support`.
/// `MasksOnly` comes from the CPU painter and leaves GPU shader status untouched.
pub fn note_outlines(support: Outlines) {
    install_raster_type_hooks();
    let value = match support {
        Outlines::Untried => 0,
        Outlines::Drawn => 1,
        Outlines::Unavailable => 2,
        Outlines::MasksOnly => return,
    };
    rune_text_types::raster::set_outlines_state(value);
}
