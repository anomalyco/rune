//! How Rune's glyphs approach CoreText's: the [`FontSmoothing`] modes and what each changes.

pub use rune_text_types::raster::{FontSmoothing, TextTuning, user_font_smoothing_queried};
#[doc(hidden)] pub use rune_text_types::raster::{
    Coverage, OutlineHint, cached_smoothing_allowed_by_user,
};

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
mod web_platform {
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen(module = "/src/raster/browser_platform.js")]
    extern "C" {
        #[wasm_bindgen(js_name = browserPlatform)]
        fn browser_platform_name() -> Option<String>;
        #[wasm_bindgen(js_name = touchPoints)]
        fn touch_points() -> u32;
    }

    /// The browser's platform name and its touch points, read once.
    #[doc(hidden)] pub fn browser_platform() -> Option<(String, u32)> {
        thread_local! {
            static PLATFORM: Option<(String, u32)> = browser_platform_name().map(|name| (name, touch_points()));
        }
        PLATFORM.with(Clone::clone)
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_text_types::raster::browser_default;

/// Glyph x phases are in sixtieths of a device pixel ([`PHASES`]), which hold every step
/// CoreGraphics quantises to (fifths to wholes).
#[doc(hidden)] pub const PHASES: f32 = 60.0;

/// How many x positions per device pixel CoreGraphics' subpixel quantisation draws a glyph of
/// `ppem` device px at: one more than the whole number of times `ppem` goes into 33⅓, at most
/// five. Fifths below 8⅓ ppem, quarters to 11.1, thirds to 16.7, halves to 33.3 and whole
/// pixels above, at every scale (measured on macOS 15.3: 1× and 2×, ppem 3–80, in ¼ steps
/// around each boundary). A ¼-point floor matches it only at 2× from 17 to 33 ppem.
#[doc(hidden)] pub fn quantisation_steps(ppem: f32) -> f32 {
    if ppem > 0.0 { (1.0 + (100.0 / 3.0 / ppem).floor()).min(5.0) } else { 5.0 }
}

/// The device pixel a glyph's quad starts at and its x phase in sixtieths of a pixel (its atlas
/// bin, [`PHASES`]), for a pen at `x` device px and a glyph of `ppem` device px. The pen floors
/// to [`quantisation_steps`] steps a pixel, as CoreGraphics' default subpixel quantisation does.
#[doc(hidden)] pub fn glyph_x(x: f32, ppem: f32) -> (f32, u8) {
    let steps = quantisation_steps(ppem);
    // Parley's pens are whole 1/256 px, so summing a line's advances in f32 only adds noise
    // (a run split by a colour span sums in a different order). Snapping to that grid drops
    // the noise without moving a pen that sits just short of a step (353 - 1/256 still floors).
    let x = ((x * 256.0).round() / 256.0 * steps).floor() / steps;
    let fx = x.floor();
    let phase = ((x - fx) * steps).round();
    if phase >= steps { (fx + 1.0, 0) } else { (fx, (phase * (PHASES / steps)) as u8) }
}

/// Coverage exponents for black and for white text with font smoothing off: the curve Skia's
/// text gamma draws a grayscale Chromium's text with, for outlines rasterised elsewhere. On Windows
/// Chromium configures it with sRGB and a contrast of 1 (`skia_gamma.rs`): light text on a dark
/// page draws much heavier than its coverage.
#[doc(hidden)]
pub const WINDOWS_GAMMA: [f32; 2] = [1.12, 0.45];
/// On Linux and ChromeOS Chromium builds Skia with `SK_GAMMA_EXPONENT=1.2` and
/// `SK_GAMMA_CONTRAST=0.2`: the same tables, fitted, give light text on a dark page only a little
/// more ink. With Windows' curve, light-on-dark text drew 7-14% more ink than Linux Chromium's.
#[doc(hidden)]
pub const LINUX_GAMMA: [f32; 2] = [1.02, 0.83];

/// A browser on a Mac, an iPhone or an iPad draws unsmoothed type with the same coverage as
/// native Apple text: WebKit and Chrome there draw through CoreText. Decided by the platform the
/// browser reports, not the WASM target OS, nor the smoothing default (an iPad's is Off, and it
/// still draws as is). Cached: this runs during glyph placement.
#[doc(hidden)] pub fn apple_coverage() -> bool {
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    {
        thread_local! { static APPLE: bool = web_platform::browser_platform().is_some_and(|p| apple_platform(&p.0)); }
        APPLE.with(|apple| *apple)
    }
    #[cfg(not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
    { cfg!(any(target_os = "macos", target_os = "ios")) }
}

/// Whether a browser's `navigator` platform is an Apple one: `MacIntel`, `iPhone`, `iPad`,
/// `iPod` (an iPad in desktop mode says `MacIntel`), or `macOS` from `userAgentData`.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
#[doc(hidden)] pub fn apple_platform(platform: &str) -> bool {
    ["mac", "iphone", "ipad", "ipod"].iter().any(|p| platform.get(..p.len()).is_some_and(|q| q.eq_ignore_ascii_case(p)))
}

/// Whether text takes Windows' Chromium gamma rather than Linux's: on Windows, and in a browser
/// on Windows, whose platform name the page reads once.
#[doc(hidden)] pub fn windows_gamma() -> bool {
    #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
    {
        thread_local! { static WIN: bool = web_platform::browser_platform().is_some_and(|p| p.0.get(..3).is_some_and(|w| w.eq_ignore_ascii_case("win"))); }
        WIN.with(|win| *win)
    }
    #[cfg(not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
    { cfg!(target_os = "windows") }
}

/// The exponent glyph coverage in `mode` is raised to when drawn in premultiplied `fill`, on
/// Apple platforms (`apple`), Windows (`windows`, Chromium's Windows gamma) or neither (Linux's).
/// With smoothing off on Linux, Windows and the web it stands in for the text gamma a browser's
/// grayscale antialiasing applies there: light text on a dark page draws heavier and dark text on
/// a light one a little lighter than coverage blended as is, keyed by the text's luminance. On macOS and iOS coverage
/// is drawn as is for `On` and `Off` (Chromium-weight outline modes keep Chromium's gamma on every OS): CoreText with smoothing off, and Safari and Chrome with
/// `-webkit-font-smoothing: antialiased`, apply no text gamma (measured on macOS 15.3 with
/// Chrome 156: the same ink as CoreText, where the gamma drew light-on-dark text up to 24%
/// heavier). With smoothing on, CoreText's dilation does that job, and with DirectWrite on
/// Windows Skia's gamma tables do; coverage is drawn as is.
#[doc(hidden)] pub fn coverage_exponent(mode: FontSmoothing, fill: [f32; 4], apple: bool, windows: bool) -> f32 {
    coverage_exponent_with_gamma(mode, fill, apple, windows, None)
}

/// Like [`coverage_exponent`], optionally replacing the built-in `[black, white]` exponent pair
/// (and skipping the built-in Windows mid-grey correction when an explicit override is supplied).
#[doc(hidden)] pub fn coverage_exponent_with_gamma(
    mode: FontSmoothing,
    fill: [f32; 4],
    apple: bool,
    windows: bool,
    gamma: Option<[f32; 2]>,
) -> f32 {
    let mode = mode.resolve_system();
    // DirectWrite masks already carry Skia's gamma for their text's luminance.
    let direct_write = matches!(mode, FontSmoothing::DirectWrite | FontSmoothing::ClearType) && windows;
    // Outline modes with Chromium's weight take its gamma on every OS, as the lab drew them.
    let chromium = mode.look().is_some_and(|l| !l.macos_weight);
    if (apple && !chromium) || direct_write || matches!(mode, FontSmoothing::On | FontSmoothing::Windfoil) || fill[3] <= 0.0 {
        return 1.0;
    }
    // Chromium-weight outline modes on Apple platforms keep Windows' curve (as the lab drew them);
    // Linux (and other non-Windows, non-Apple targets) takes Linux Chromium's gamma across `Off`
    // and every Chromium-weight outline mode.
    let [black, white] = gamma.unwrap_or(if windows || apple { WINDOWS_GAMMA } else { LINUX_GAMMA });
    let luma = ((0.2126 * fill[0] + 0.7152 * fill[1] + 0.0722 * fill[2]) / fill[3]).clamp(0.0, 1.0);
    let line = black + (white - black) * luma;
    if windows && gamma.is_none() { line + windows_correction(luma * 255.0) } else { line }
}

/// What Chromium's grayscale text on Windows adds to `WINDOWS_GAMMA`'s straight line, by the
/// text's luma (0-255, as the line reads it: the fill reaches here sRGB-encoded). Chromium picks
/// one of Skia's eight gamma tables by the colour's luma (`windows/skia_gamma.rs`), and those
/// aren't a line: luma 32-127 keeps nearly black's weight before it falls, so mid-greys on a
/// light background drew heavier than Chromium's. Each point is the exponent that gives Windfoil's
/// coverage Chromium's ink for a grey of that luma (Inter and Plex Mono, 1x and 1.875x), less the
/// line's. Above luma 173.5 the line stays as is: a negative correction on near-white text
/// regressed dark-theme app text (`#fafafa` / `#ffffff`) against Chromium at both 1x and 1.5x.
/// The line already draws Chromium's ink to within 1.5% at black, `#161616`, `#808080` and
/// `#aeaeae`, so the correction is 0 around those and they draw exactly as before.
const WINDOWS_CORRECTION: [(f32, f32); 9] = [
    (22.5, 0.0), (48.0, 0.143), (80.0, 0.148), (92.0, 0.177), (112.0, 0.107), (127.5, 0.0), (128.5, 0.0),
    (144.0, 0.078), (173.5, 0.0),
];

/// [`WINDOWS_CORRECTION`] at `luma` (0-255), linear between its points and 0 outside them.
fn windows_correction(luma: f32) -> f32 {
    let mut prev = (0.0, 0.0);
    for (at, by) in WINDOWS_CORRECTION {
        if luma <= at {
            return prev.1 + (by - prev.1) * (luma - prev.0) / (at - prev.0);
        }
        prev = (at, by);
    }
    0.0
}

/// Removes the white-on-dark gamma Skia bakes into browser 2D canvas alpha masks (`platform_face`
/// draws with `fillStyle = '#fff'`), recovering linear coverage before atlas upload so the shader's
/// [`coverage_exponent`] is applied only once.
///
/// - Apple hosts (`apple`): CoreText on a transparent 2D canvas emits linear unsmoothed coverage,
///   so `data` is left unchanged.
/// - Windows hosts (`windows`): Skia's `SkMaskGamma` bucket 7 (`#fff`) reduces to pure IEC
///   61966-2-1 `srgb_encode` (contrast tapers to zero at `lin_dst = 0`; see `windows::skia_gamma`),
///   so `data` is mapped through its `srgb_decode` inverse LUT.
/// - Linux and other non-Apple, non-Windows hosts: Skia bakes `LINUX_GAMMA[1]`, so `data` is
///   mapped through the `1.0 / LINUX_GAMMA[1]` inverse LUT.
#[doc(hidden)]
pub fn unbake_platform_mask(data: &mut [u8], apple: bool, windows: bool) {
    if apple {
        return;
    }
    let lut = if windows {
        static WINDOWS_LUT: std::sync::OnceLock<[u8; 256]> = std::sync::OnceLock::new();
        WINDOWS_LUT.get_or_init(|| {
            std::array::from_fn(|i| {
                let v = rune_core::color::srgb_decode(i as f32 / 255.0);
                (255.0 * v + 0.5).floor().clamp(0.0, 255.0) as u8
            })
        })
    } else {
        static LINUX_LUT: std::sync::OnceLock<[u8; 256]> = std::sync::OnceLock::new();
        LINUX_LUT.get_or_init(|| {
            let inv = 1.0 / LINUX_GAMMA[1];
            std::array::from_fn(|i| {
                let v = (i as f32 / 255.0).powf(inv);
                (255.0 * v + 0.5).floor().clamp(0.0, 255.0) as u8
            })
        })
    };
    for byte in data {
        *byte = lut[usize::from(*byte)];
    }
}

/// Calls [`unbake_platform_mask`] with the host-OS flags from [`apple_coverage`] and
/// [`windows_gamma`].
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
#[doc(hidden)]
pub fn unbake_platform_mask_in_place(data: &mut [u8]) {
    unbake_platform_mask(data, apple_coverage(), windows_gamma());
}
