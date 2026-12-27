//! Rasterization mode, subpixel order, glyph effect, and Apple pipeline PODs.

mod tuning;
pub use tuning::TextTuning;

#[cfg(feature = "full-raster")]
use std::sync::OnceLock;
#[cfg(feature = "full-raster")]
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// Glyph key tag base for Windfoil outline-drawn modes (`FontSmoothing::outline_key`).
#[doc(hidden)]
pub const WINDFOIL_KEY: u8 = 0x40;
/// Glyph key tag for a stroked outline mask (`GlyphEffect::Stroke`).
#[doc(hidden)]
pub const STROKE_KEY: u8 = 0x20;
/// Glyph key tag for a drop-shadow mask (`GlyphEffect::Shadow`).
#[doc(hidden)]
pub const SHADOW_KEY: u8 = 0x21;

#[cfg(feature = "full-raster")]
static DUAL_SOURCE_HOOK: OnceLock<fn() -> Option<bool>> = OnceLock::new();
#[cfg(feature = "full-raster")]
static SYSTEM_SMOOTHING_HOOK: OnceLock<fn() -> FontSmoothing> = OnceLock::new();
/// What the last renderer said about outline glyphs: 0 nothing yet, 1 drawn, 2 unavailable.
#[cfg(feature = "full-raster")]
static OUTLINES: AtomicU8 = AtomicU8::new(0);
#[cfg(all(target_os = "macos", feature = "full-raster"))]
static ALLOWED: OnceLock<bool> = OnceLock::new();
#[cfg(feature = "full-raster")]
static USER_SMOOTHING_QUERIED: AtomicBool = AtomicBool::new(false);

/// Registers the renderer dual-source blending query backing [`FontSmoothing::support`].
#[doc(hidden)]
pub fn register_dual_source_hook(_hook: fn() -> Option<bool>) {
    #[cfg(feature = "full-raster")]
    DUAL_SOURCE_HOOK.set(_hook).ok();
}

/// Registers the host OS font-smoothing resolver backing [`FontSmoothing::System`].
#[doc(hidden)]
pub fn register_system_smoothing_hook(_hook: fn() -> FontSmoothing) {
    #[cfg(feature = "full-raster")]
    SYSTEM_SMOOTHING_HOOK.set(_hook).ok();
}

/// Updates the outline-shader availability code (`0` untried, `1` drawn, `2` unavailable)
/// backing [`FontSmoothing::support`].
#[doc(hidden)]
#[inline]
pub fn set_outlines_state(_value: u8) {
    #[cfg(feature = "full-raster")]
    OUTLINES.store(_value, Ordering::Relaxed);
}

/// What a browser's page text draws like, from its `navigator` platform and touch points:
/// Safari, Chrome and Firefox on a Mac draw with font smoothing unless a page turns it off.
/// iPhones and iPads never smooth, and an iPad reports itself as a Mac with a touch screen.
#[doc(hidden)]
pub fn browser_default(platform: &str, touch_points: u32) -> FontSmoothing {
    let mac = platform.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("mac"));
    if mac && touch_points <= 1 { FontSmoothing::On } else { FontSmoothing::Off }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
fn browser_classic() -> FontSmoothing {
    thread_local! {
        static MODE: FontSmoothing = probe_browser_classic();
    }
    MODE.with(|mode| *mode)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
fn probe_browser_classic() -> FontSmoothing {
    use wasm_bindgen::JsValue;

    let Ok(nav) = js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("navigator")) else {
        return FontSmoothing::Off;
    };
    if !nav.is_object() {
        return FontSmoothing::Off;
    }
    let uad_platform = js_sys::Reflect::get(&nav, &JsValue::from_str("userAgentData"))
        .ok()
        .filter(JsValue::is_object)
        .and_then(|uad| js_sys::Reflect::get(&uad, &JsValue::from_str("platform")).ok())
        .and_then(|v| v.as_string())
        .filter(|s| !s.is_empty());
    let platform = uad_platform.or_else(|| {
        js_sys::Reflect::get(&nav, &JsValue::from_str("platform"))
            .ok()
            .and_then(|v| v.as_string())
    });
    let Some(platform) = platform else {
        return FontSmoothing::Off;
    };
    let touch_points = js_sys::Reflect::get(&nav, &JsValue::from_str("maxTouchPoints"))
        .ok()
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0)
        .map_or(0u32, |v| v.min(f64::from(u32::MAX)) as u32);
    browser_default(&platform, touch_points)
}

/// Whether the user lets text smooth: false only when `AppleFontSmoothing` reads 0 for this app
/// (its own domain or the global one), as AppKit, SwiftUI and GPUI read it. A string counts as
/// its number, as `NSUserDefaults` reads one.
#[cfg(all(target_os = "macos", feature = "full-raster"))]
#[allow(unsafe_code)]
fn macos_smoothing_allowed_by_user() -> bool {
    use rune_objc::cf::{CFNumberGetTypeID, CFStringGetTypeID, CFStringRef, CFTypeRef};
    use rune_objc::{CFNumber, CFString, CFType, CfRef};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFPreferencesCurrentApplication: CFStringRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C-unwind" {
        fn CFPreferencesCopyAppValue(key: CFStringRef, application_id: CFStringRef) -> CFTypeRef;
    }

    let key = CFString::from_str("AppleFontSmoothing");
    // SAFETY: `key` is a live `CFString`, `kCFPreferencesCurrentApplication` is a constant
    // CoreFoundation exports for the life of the process, and `CFPreferencesCopyAppValue`
    // returns null or a `+1` retained object per the Copy Rule.
    let value = unsafe {
        let raw = CFPreferencesCopyAppValue(key.as_ptr(), kCFPreferencesCurrentApplication);
        CfRef::from_create_rule(raw.cast::<CFType>())
    };
    let Some(value) = value else { return true };
    let ty = value.type_id();
    // SAFETY: `CFNumberGetTypeID` and `CFStringGetTypeID` are always safe to call.
    let (number_ty, string_ty) = unsafe { (CFNumberGetTypeID(), CFStringGetTypeID()) };
    let level = if ty == number_ty {
        // SAFETY: `value.type_id()` matched `CFNumberGetTypeID()`.
        unsafe { value.cast::<CFNumber>() }.to_i64()
    } else if ty == string_ty {
        // SAFETY: `value.type_id()` matched `CFStringGetTypeID()`.
        unsafe { value.cast::<CFString>() }.to_string_utf8().trim().parse::<i64>().ok()
    } else {
        None
    };
    level != Some(0)
}

#[cfg(feature = "full-raster")]
fn smoothing_allowed_by_user() -> bool {
    USER_SMOOTHING_QUERIED.store(true, Ordering::Relaxed);
    #[cfg(target_os = "macos")]
    {
        *ALLOWED.get_or_init(macos_smoothing_allowed_by_user)
    }
    #[cfg(not(target_os = "macos"))]
    true
}

/// Whether the host macOS `AppleFontSmoothing` preference has been queried in this process.
#[doc(hidden)]
pub fn user_font_smoothing_queried() -> bool {
    #[cfg(feature = "full-raster")]
    {
        USER_SMOOTHING_QUERIED.load(Ordering::Relaxed)
    }
    #[cfg(not(feature = "full-raster"))]
    {
        false
    }
}

/// Cached value of `smoothing_allowed_by_user` if already queried in this process, without
/// triggering a `CFPreferences` lookup otherwise.
#[doc(hidden)]
pub fn cached_smoothing_allowed_by_user() -> Option<bool> {
    #[cfg(all(target_os = "macos", feature = "full-raster"))]
    {
        ALLOWED.get().copied()
    }
    #[cfg(all(not(target_os = "macos"), feature = "full-raster"))]
    {
        USER_SMOOTHING_QUERIED.load(Ordering::Relaxed).then_some(true)
    }
    #[cfg(not(feature = "full-raster"))]
    {
        None
    }
}

/// Which stages of CoreGraphics' glyph pipeline run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ApplePipeline {
    /// The colour-keyed outline dilation: CoreText's font smoothing.
    pub dilate: bool,
    /// CoreGraphics' curve flattening; off, the analytic rasterizer flattens.
    pub flatten: bool,
    /// The y autohinter at integer ppem 7–18 with zero vertical phase.
    pub hint: bool,
}

impl ApplePipeline {
    /// CoreText with font smoothing on, the macOS default.
    pub const SMOOTHED: ApplePipeline = ApplePipeline { dilate: true, flatten: true, hint: true };
    /// CoreText with smoothing off (`CGContextSetShouldSmoothFonts(false)`, a browser's
    /// `-webkit-font-smoothing: antialiased`): it still flattens and autohints.
    pub const UNSMOOTHED: ApplePipeline = ApplePipeline { dilate: false, flatten: true, hint: true };

    /// A glyph key's tag for this pipeline.
    #[doc(hidden)]
    pub fn bits(self) -> u8 {
        (self.dilate as u8) | (self.flatten as u8) << 1 | (self.hint as u8) << 2
    }
}

/// How glyphs are rasterised and placed: CoreGraphics' glyph pipeline (`On`, `Off`), DirectWrite
/// (`DirectWrite`, `ClearType`), or GPU outline rendering (`Windfoil`, `WindfoilChromium`, `Slug`,
/// `HintedGpu`, `Hinted`, `WindfoilRgb`). Set app-wide with `App::font_smoothing`, or at run time
/// with `Tx::set_font_smoothing`, which redraws with glyphs rasterised for the new mode.
///
/// The default is [`FontSmoothing::On`] on macOS and in a Mac's browser, and
/// [`FontSmoothing::WindfoilChromium`] everywhere else (Windows, Linux, iOS, the web); every mode
/// can be chosen on every OS. `On` and `Off` work on any OS (they are arithmetic on outlines, not
/// calls into CoreText): both floor pens to CoreGraphics' subpixel steps (`quantisation_steps`),
/// flatten curves and hint small sizes as CoreGraphics does. Windows blend in sRGB-encoded space,
/// as CoreGraphics does, unless the app sets `App::srgb_blend`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontSmoothing {
    /// Text that matches CoreText's with font smoothing on (macOS's default): the pipeline plus
    /// font smoothing's outline dilation, which grows outlines by a radius set by the text
    /// colour's luminance and the device ppem ([`ApplePipeline::SMOOTHED`]). The default on
    /// macOS, and on the web in a Mac's browser, which draws the page's own text this way. On
    /// macOS it draws as `Off` when the user turned smoothing off (`AppleFontSmoothing` 0).
    On,
    /// Text that matches CoreText with font smoothing off, which is what macOS browsers draw
    /// for `-webkit-font-smoothing: antialiased`: the pipeline without the dilation
    /// ([`ApplePipeline::UNSMOOTHED`]). Lighter than `On`. Linux and the web other than a Mac's
    /// browser drew with it before `Windfoil`.
    Off,
    /// Text that matches Chromium's on Windows: DirectWrite rasterises each glyph as Skia asks it
    /// to (the rendering mode the font's `gasp` table picks, its hints, grayscale antialiasing),
    /// pens sit on quarter pixels, and Skia's text gamma and contrast weigh the coverage by the
    /// text's luminance. Elsewhere, without DirectWrite, it draws as `Off`.
    DirectWrite,
    /// Rune's own text with CoreText's weight, the same on every platform: each
    /// glyph's exact pixel coverage from its outline (Windfoil's box filter), grown by CoreText's
    /// font smoothing dilation (times `TEXT_WEIGHT`, so its ink matches CoreText's), with
    /// coverage drawn as is and pens on quarter pixels. Masks at rest are filled on the GPU by the
    /// shader that draws text whose scale moves (zooms, presence scales, text flights) straight
    /// from its outlines, so it stays sharp and doesn't change when it lands. Where the renderer
    /// can't draw outlines, the CPU fills the same masks and moving text draws from them.
    Windfoil,
    /// Windfoil with Chromium's weight, and the default everywhere but macOS and a Mac's browser:
    /// each glyph's exact box coverage of its outline, with no dilation, drawn through Skia's
    /// text gamma (the luminance-keyed exponent `Off` takes off macOS), as Chromium's grayscale
    /// text weighs. Off macOS a face that carries TrueType hints (IBM Plex Mono, Segoe UI) runs
    /// them vertically where its `gasp` asks, as DirectWrite does for Chromium; a face without
    /// (Inter) draws its design outline. Pens on quarter pixels in x and whole pixels in y, as
    /// Chromium places them. At rest and in motion it draws as
    /// `Windfoil` does (GPU-filled masks, outlines while its scale moves, the CPU's fill where the
    /// renderer has no outline shader).
    WindfoilChromium,
    /// Slug's coverage (Lengyel): the winding along a horizontal and a vertical ray through each
    /// pixel, each spread over the pixel's width, averaged; of the design outline, through Skia's
    /// text gamma. Drawn by the same shader and store as Windfoil, so it needs the renderer's
    /// Windfoil shader: without it the CPU fills Windfoil's box coverage instead.
    Slug,
    /// FreeType's light autohint (skrifa's) moves the outline's heights onto the pixel grid at
    /// each size, then Windfoil's box coverage, through Skia's text gamma. Pens on quarter pixels.
    HintedGpu,
    /// What Chromium draws on Linux: the light-autohinted outline (FreeType's `hintslight`) on
    /// whole-pixel pens, with grayscale box coverage through Skia's text gamma. On Windows
    /// Chromium's text is `DirectWrite`'s.
    Hinted,
    /// `WindfoilChromium` per subpixel: Windfoil's analytic 1 px box filter centered on each
    /// third of a pixel (red to blue), blended channel by channel with dual-source blending.
    /// Uses Windfoil's own outline hinting and box filter rather than DirectWrite's
    /// `CLEARTYPE_3x1` masks; choose [`Self::ClearType`] on Windows when DirectWrite parity is
    /// required. Inside layers, and where the GPU can't blend that way, it draws as
    /// `WindfoilChromium`.
    WindfoilRgb,
    /// Windows only: DirectWrite's ClearType (`CLEARTYPE_3x1`, Skia's gamma per channel),
    /// blended channel by channel, as Chromium draws text on an opaque background. Inside layers,
    /// and where the GPU can't blend that way, it draws as `DirectWrite`.
    ClearType,
    /// Follows the host operating system's font-smoothing preference.
    ///
    /// On Windows this reads `SPI_GETFONTSMOOTHING` and `SPI_GETFONTSMOOTHINGTYPE`, drawing
    /// [`Self::ClearType`] when ClearType (`FE_FONTSMOOTHINGCLEARTYPE`) is enabled and
    /// [`Self::DirectWrite`] for standard smoothing or when smoothing is disabled, refreshing
    /// live on `WM_SETTINGCHANGE`. On macOS and in a Mac's browser it resolves to [`Self::On`]
    /// (which honours `AppleFontSmoothing = 0`); elsewhere it resolves to
    /// [`Self::WindfoilChromium`].
    System,
}

impl Default for FontSmoothing {
    fn default() -> Self {
        #[cfg(feature = "full-raster")]
        {
            match FontSmoothing::classic() {
                FontSmoothing::On => FontSmoothing::On,
                _ => FontSmoothing::WindfoilChromium,
            }
        }
        #[cfg(not(feature = "full-raster"))]
        {
            FontSmoothing::Off
        }
    }
}

impl FontSmoothing {
    /// The mode this OS drew with before `Windfoil`: `On` on macOS and in a Mac's browser,
    /// `DirectWrite` on Windows and `Off` elsewhere. Where it's `On` it stays the default; an
    /// app's setting offers it as the way back elsewhere.
    pub fn classic() -> FontSmoothing {
        #[cfg(feature = "full-raster")]
        {
            // macOS only, not iOS: `On` reproduces CoreGraphics as measured on a Mac, not on iOS.
            if cfg!(target_os = "macos") {
                FontSmoothing::On
            } else if cfg!(target_os = "windows") {
                FontSmoothing::DirectWrite
            } else {
                #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
                {
                    browser_classic()
                }
                #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
                {
                    FontSmoothing::Off
                }
            }
        }
        #[cfg(not(feature = "full-raster"))]
        {
            FontSmoothing::Off
        }
    }
}

impl FontSmoothing {
    /// Resolves [`FontSmoothing::System`] to a concrete mode using the registered host hook on
    /// Windows, or the platform default elsewhere. Concrete modes return `self`.
    #[doc(hidden)]
    #[inline]
    pub fn resolve_system(self) -> FontSmoothing {
        if self != FontSmoothing::System {
            return self;
        }
        #[cfg(feature = "full-raster")]
        {
            if let Some(hook) = SYSTEM_SMOOTHING_HOOK.get() {
                let resolved = hook();
                if resolved != FontSmoothing::System {
                    return resolved;
                }
            }
            if cfg!(target_os = "windows") {
                FontSmoothing::ClearType
            } else {
                FontSmoothing::default()
            }
        }
        #[cfg(not(feature = "full-raster"))]
        {
            FontSmoothing::Off
        }
    }

    /// The CoreGraphics stages glyphs rasterise with: all of them for `On`, all but the
    /// dilation for `Off` (and for `DirectWrite` where DirectWrite can't draw a glyph). On macOS
    /// `On` draws as `Off` when the user turned smoothing off (`AppleFontSmoothing` 0), as AppKit
    /// and SwiftUI then do.
    pub fn pipeline(self) -> ApplePipeline {
        let mode = self.resolve_system();
        #[cfg(feature = "full-raster")]
        {
            match mode {
                FontSmoothing::On => mode.pipeline_with_user_smoothing(smoothing_allowed_by_user()),
                _ => mode.pipeline_with_user_smoothing(true),
            }
        }
        #[cfg(not(feature = "full-raster"))]
        {
            if matches!(mode, FontSmoothing::On) {
                ApplePipeline::SMOOTHED
            } else {
                ApplePipeline::UNSMOOTHED
            }
        }
    }

    /// [`Self::pipeline`] with macOS's `AppleFontSmoothing` user setting supplied explicitly
    /// (`true` ignores a host `AppleFontSmoothing = 0`, as deterministic headless snapshots do).
    #[doc(hidden)]
    pub fn pipeline_with_user_smoothing(self, user_smoothing_allowed: bool) -> ApplePipeline {
        match self.resolve_system() {
            FontSmoothing::On if !user_smoothing_allowed => ApplePipeline::UNSMOOTHED,
            FontSmoothing::On | FontSmoothing::Windfoil => ApplePipeline::SMOOTHED,
            _ => ApplePipeline::UNSMOOTHED,
        }
    }

    /// How a mode drawn from outlines (`text/windfoil.rs`) draws them; None for the others.
    #[doc(hidden)]
    pub fn look(self) -> Option<Look> {
        let chromium = |coverage, hint, whole_pens| Look { macos_weight: false, coverage, hint, whole_pens };
        Some(match self.resolve_system() {
            FontSmoothing::Windfoil => Look { macos_weight: true, coverage: Coverage::Box, hint: OutlineHint::CoreGraphics, whole_pens: false },
            FontSmoothing::WindfoilChromium => chromium(Coverage::Box, OutlineHint::DirectWrite, false),
            FontSmoothing::Slug => chromium(Coverage::Slug, OutlineHint::None, false),
            FontSmoothing::HintedGpu => chromium(Coverage::Box, OutlineHint::Auto, false),
            FontSmoothing::Hinted => chromium(Coverage::Box, OutlineHint::Auto, true),
            FontSmoothing::WindfoilRgb => chromium(Coverage::Rgb, OutlineHint::DirectWrite, false),
            FontSmoothing::On
            | FontSmoothing::Off
            | FontSmoothing::DirectWrite
            | FontSmoothing::ClearType
            | FontSmoothing::System => return None,
        })
    }

    /// The glyph key tag of an outline-drawn mode's masks: one per mode, so none share masks.
    #[doc(hidden)]
    pub fn outline_key(self) -> Option<u8> {
        let n = match self.resolve_system() {
            FontSmoothing::Windfoil => 0,
            FontSmoothing::WindfoilChromium => 1,
            FontSmoothing::Slug => 2,
            FontSmoothing::HintedGpu => 3,
            FontSmoothing::Hinted => 4,
            FontSmoothing::WindfoilRgb => 5,
            FontSmoothing::On
            | FontSmoothing::Off
            | FontSmoothing::DirectWrite
            | FontSmoothing::ClearType
            | FontSmoothing::System => return None,
        };
        Some(WINDFOIL_KEY | n)
    }

    /// Whether it draws subpixel masks, three coverages a pixel.
    #[doc(hidden)]
    pub fn lcd(self) -> bool {
        matches!(self.resolve_system(), FontSmoothing::WindfoilRgb | FontSmoothing::ClearType)
    }

    /// What a subpixel mode draws as while subpixel text can't draw here (`lcd_ok` false): its
    /// grayscale twin. Every other mode draws as itself.
    #[doc(hidden)]
    pub fn drawn(self, lcd_ok: bool) -> FontSmoothing {
        match self.resolve_system() {
            FontSmoothing::WindfoilRgb if !lcd_ok => FontSmoothing::WindfoilChromium,
            FontSmoothing::ClearType if !lcd_ok => FontSmoothing::DirectWrite,
            mode => mode,
        }
    }
}

/// How an outline-drawn mode draws a glyph ([`FontSmoothing::look`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct Look {
    /// CoreText's dilation (times `TEXT_WEIGHT`) and coverage as is; otherwise no dilation and
    /// Skia's text gamma.
    pub macos_weight: bool,
    pub coverage: Coverage,
    pub hint: OutlineHint,
    /// Pens on whole pixels rather than quarters.
    pub whole_pens: bool,
}

/// The coverage function the outline shader integrates (`outline.wgsl`, the instance's `border.w`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Coverage {
    Box = 0,
    Slug = 1,
    /// The box over each subpixel in RGB order: three coverages a pixel. A mask's fill takes 3,
    /// one subpixel a texel.
    Rgb = 2,
    /// The box over each subpixel in BGR order: three coverages a pixel with flipped horizontal
    /// subpixel offsets (`+1/3, 0, -1/3`).
    Bgr = 4,
}

/// What moves an outline onto the pixel grid before its coverage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum OutlineHint {
    None,
    /// CoreGraphics' y autohint, applied in the shader.
    CoreGraphics,
    /// FreeType's light autohint (skrifa), baked into the glyph's record at its size.
    Auto,
    /// What DirectWrite does for Chromium on Windows: a face with TrueType hints runs them
    /// vertically where its `gasp` table asks for grid fitting, baked into the record at its
    /// size; a face without hints draws its design outline. Off on macOS, where Chromium's text
    /// (CoreText's) isn't hinted.
    DirectWrite,
}

/// Whether `mode` draws as named here.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmoothingSupport {
    Yes,
    /// It draws, as the reason says, not quite as named.
    Fallback(&'static str),
    /// It can't draw here: the reason, in a line.
    No(&'static str),
}

impl FontSmoothing {
    /// Every mode, in the order a setting lists them.
    pub const ALL: [FontSmoothing; 11] = [
        FontSmoothing::System,
        FontSmoothing::Windfoil,
        FontSmoothing::WindfoilChromium,
        FontSmoothing::Slug,
        FontSmoothing::WindfoilRgb,
        FontSmoothing::HintedGpu,
        FontSmoothing::Hinted,
        FontSmoothing::DirectWrite,
        FontSmoothing::ClearType,
        FontSmoothing::On,
        FontSmoothing::Off,
    ];

    /// Whether this machine draws `self` as named, and if not, why in a line.
    pub fn support(self) -> SmoothingSupport {
        #[cfg(feature = "full-raster")]
        {
            let mode = self.resolve_system();
            let outlines_out = OUTLINES.load(Ordering::Relaxed) == 2;
            let no_dual = DUAL_SOURCE_HOOK.get().and_then(|f| f()) == Some(false);
            match mode {
                FontSmoothing::DirectWrite if !cfg!(target_os = "windows") => SmoothingSupport::No("DirectWrite is Windows only"),
                FontSmoothing::ClearType if !cfg!(target_os = "windows") => SmoothingSupport::No("ClearType is Windows only"),
                FontSmoothing::WindfoilRgb | FontSmoothing::ClearType if no_dual || outlines_out => {
                    SmoothingSupport::Fallback("This GPU can't blend subpixel text (dual-source blending), so it draws grayscale")
                }
                FontSmoothing::Slug if outlines_out => SmoothingSupport::No("Slug draws on the GPU, and this renderer can't build its shader"),
                FontSmoothing::Hinted | FontSmoothing::HintedGpu if cfg!(all(target_arch = "wasm32", target_os = "unknown")) => {
                    SmoothingSupport::Fallback("Autohinting is unavailable on web; using grayscale")
                }
                _ if outlines_out && mode.look().is_some() => {
                    SmoothingSupport::Fallback("This renderer can't build the outline shader: the CPU fills the same coverage, and moving text scales its masks")
                }
                _ => SmoothingSupport::Yes,
            }
        }
        #[cfg(not(feature = "full-raster"))]
        {
            if matches!(self, FontSmoothing::Off | FontSmoothing::On | FontSmoothing::System) {
                SmoothingSupport::Yes
            } else {
                SmoothingSupport::No("requires text-full")
            }
        }
    }
}

/// Per-glyph mask effect rasterized into the alpha atlas (`TextSystem::set_glyph_effect`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub enum GlyphEffect {
    /// Stroked glyph outline expanding `width_px` device pixels outward from the contour (centred
    /// stroke width `2.0 * width_px` with round joins and caps) so drawing it behind the fill
    /// yields a crisp `width_px` outline with no interior seam.
    Stroke { width_px: f32 },
    /// Glyph silhouette (unioned with `stroke_px` when positive), optionally blurred by CSS blur
    /// radius `blur_px` (`sigma = blur_px * 0.5`).
    Shadow { stroke_px: f32, blur_px: f32 },
}

impl GlyphEffect {
    #[doc(hidden)]
    pub fn key_bits(self) -> (u8, u32) {
        match self {
            GlyphEffect::Stroke { width_px } => (STROKE_KEY, u32::from(quantize_px(width_px)) << 16),
            GlyphEffect::Shadow { stroke_px, blur_px } => {
                let s = u32::from(quantize_px(stroke_px));
                let b = u32::from(quantize_px(blur_px));
                (SHADOW_KEY, (s << 16) | b)
            }
        }
    }
}

/// Quantizes a non-negative device-pixel radius/width to 1/16th px steps so sub-ulp float noise
/// hits the same atlas cache entry.
#[inline]
fn quantize_px(px: f32) -> u16 {
    if !px.is_finite() || px <= 0.0 { 0 } else { (px * 16.0).round().clamp(1.0, 65535.0) as u16 }
}

/// Horizontal subpixel layout of the target display for LCD subpixel text rendering
/// ([`FontSmoothing::WindfoilRgb`](crate::FontSmoothing::WindfoilRgb),
/// [`FontSmoothing::ClearType`](crate::FontSmoothing::ClearType)).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SubpixelOrder {
    /// Standard horizontal RGB stripe (`R` left, `G` center, `B` right).
    #[default]
    Rgb,
    /// Reversed horizontal BGR stripe (`B` left, `G` center, `R` right), common on 4K/TV/OLED/IPS
    /// panels and 180°-rotated RGB monitors.
    Bgr,
    /// No horizontal RGB/BGR stripe (ClearType disabled, flat/non-stripe panel, or vertical
    /// `vrgb`/`vbgr` orientation). LCD modes fall back to their grayscale twin
    /// (`WindfoilChromium` / `DirectWrite`).
    Flat,
}

impl SubpixelOrder {
    /// Whether this order swaps the red and blue subpixel channels relative to RGB.
    #[inline]
    pub const fn is_bgr(self) -> bool {
        matches!(self, Self::Bgr)
    }

    /// Whether horizontal 3x1 LCD subpixel rendering should be used on this panel.
    #[inline]
    pub const fn allows_lcd(self) -> bool {
        !matches!(self, Self::Flat)
    }

    #[doc(hidden)]
    pub const fn to_tag(self) -> u8 {
        match self {
            Self::Rgb => 1,
            Self::Bgr => 2,
            Self::Flat => 3,
        }
    }

    #[doc(hidden)]
    pub const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(Self::Rgb),
            2 => Some(Self::Bgr),
            3 => Some(Self::Flat),
            _ => None,
        }
    }
}

/// The bucket (`q * 4`, `0..=4`) of a linear-sRGB colour: Rec. 709 luminance rounded to quarters,
/// half away from zero. Alpha and the background play no part.
#[doc(hidden)]
#[inline]
pub fn luminance_bucket([r, g, b]: [f64; 3]) -> u8 {
    let y = b.mul_add(0.0722, r.mul_add(0.2126, g * 0.7152));
    (y * 4.0).round().clamp(0.0, 4.0) as u8
}

/// How heavily macOS font smoothing thickens glyphs of one text colour.
///
/// Glyphs whose [`SmoothingInk`] values are equal share a mask at the same font, size, and
/// subpixel phase, so this can be stored directly in a glyph atlas key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SmoothingInk(u8);

impl SmoothingInk {
    /// Returns the smoothing luminance bucket for a linear-sRGB `color`. Alpha is ignored.
    #[inline]
    pub fn of(color: rune_core::color::Color) -> Self {
        Self(luminance_bucket([color.r, color.g, color.b].map(f64::from)))
    }

    /// Raw luminance bucket (`0..=4`).
    #[doc(hidden)]
    #[inline]
    pub const fn bucket(self) -> u8 {
        self.0
    }
}

/// Tight integer bounding box of a rasterized glyph coverage mask in device pixels, relative to
/// the glyph's pen origin on the baseline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MaskPlacement {
    /// Horizontal offset in device pixels from the floored pen x to the mask's left edge.
    pub left: i32,
    /// Vertical offset in device pixels above the baseline to the mask's top edge.
    pub top: i32,
    /// Mask width in device pixels (row stride of the returned 8-bit alpha buffer).
    pub width: u32,
    /// Mask height in device pixels.
    pub height: u32,
}
