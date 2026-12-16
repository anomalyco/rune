//! Per-element system material appearance overrides (`MaterialParams`), macOS
//! `NSVisualEffectMaterial` presets (`MacVisualEffectMaterial`), and 16-bit fade-mask pixel
//! generation for macOS `NSVisualEffectView.maskImage`.

use super::SystemMaterial;
use crate::Color;
use crate::native_view::cutout::{ClipCutout, ClipMask, MaskPlan};

/// Maximum backdrop saturation multiplier supported by [`MaterialParams::saturation`].
pub(crate) const MAX_MATERIAL_SATURATION: f32 = 4.0;

/// Maximum backdrop Gaussian blur radius in points supported by [`MaterialParams::blur`].
pub(crate) const MAX_MATERIAL_BLUR: f32 = 128.0;

/// Maximum backdrop brightness gain supported by [`MaterialParams::brightness`].
pub(crate) const MAX_MATERIAL_BRIGHTNESS: f32 = 4.0;

/// Default Gaussian blur radius in points for [`SystemMaterial::Backdrop`] when
/// [`MaterialParams::blur`] is unset.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) const DEFAULT_BACKDROP_BLUR: f32 = 24.0;

/// Rec. 709 luma weights for [`SystemMaterial::Backdrop`] saturation matrices.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
const BACKDROP_LUMA_R: f32 = 0.2126;
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
const BACKDROP_LUMA_G: f32 = 0.7152;
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
const BACKDROP_LUMA_B: f32 = 0.0722;

/// Width (or height for Y-only) in pixels of a 1D linear fade mask (`1024 × 1` or `1 × 1024`,
/// `4 KiB` of 16-bit premultiplied `DeviceGray` + alpha).
#[cfg(any(test, target_os = "macos"))]
pub(crate) const FADE_MASK_1D_LEN: usize = 1024;

/// Width and height in pixels of a 2D separable fade mask (`128 × 128`, `64 KiB` of 16-bit
/// premultiplied `DeviceGray` + alpha).
#[cfg(any(test, target_os = "macos"))]
pub(crate) const FADE_MASK_2D_LEN: usize = 128;

/// Maximum cached fade mask entries per window.
#[cfg(any(test, target_os = "macos"))]
pub(crate) const MAX_MASK_CACHE_ENTRIES: usize = 8;

/// Maximum decoded fade mask pixel bytes cached per window (`256 KiB`).
#[cfg(any(test, target_os = "macos"))]
pub(crate) const MAX_MASK_CACHE_BYTES: usize = 256 * 1024;

const fn clamp_param(v: f32, max: f32) -> Option<f32> {
    if !v.is_finite() {
        None
    } else if v <= 0.0 {
        Some(0.0)
    } else if v > max {
        Some(max)
    } else {
        Some(v)
    }
}

const fn clamp_signed(v: f32, min: f32, max: f32) -> Option<f32> {
    if !v.is_finite() {
        None
    } else if v < min {
        Some(min)
    } else if v > max {
        Some(max)
    } else if v == 0.0 {
        Some(0.0)
    } else {
        Some(v)
    }
}

const fn sanitize_fade(start: f32, end: f32) -> Option<(f32, f32)> {
    let Some(a) = clamp_param(start, 1.0) else {
        return None;
    };
    let Some(b) = clamp_param(end, 1.0) else {
        return None;
    };
    if a == 1.0 && b == 1.0 {
        None
    } else {
        Some((a, b))
    }
}

/// Modern semantic AppKit `NSVisualEffectMaterial` presets selectable per element via
/// [`MaterialParams::macos_material`].
///
/// Applies on macOS whenever an element is backed by `NSVisualEffectView` (`SystemMaterial::Popover`,
/// `SystemMaterial::Sidebar`, or `SystemMaterial::Glass` in legacy mode / before macOS 26).
/// Ignored on `NSGlassEffectView` (Liquid Glass) and on non-macOS platforms.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MacVisualEffectMaterial {
    /// Material used by window titlebars (`NSVisualEffectMaterialTitlebar`).
    #[doc(alias = "NSVisualEffectMaterialTitlebar")]
    Titlebar,
    /// Material used to indicate selection in table views and menus (`NSVisualEffectMaterialSelection`).
    #[doc(alias = "NSVisualEffectMaterialSelection")]
    Selection,
    /// Material used by menus (`NSVisualEffectMaterialMenu`).
    #[doc(alias = "NSVisualEffectMaterialMenu")]
    Menu,
    /// Material used in the background of popovers (`NSVisualEffectMaterialPopover`).
    #[doc(alias = "NSVisualEffectMaterialPopover")]
    Popover,
    /// Material used in the background of window sidebars (`NSVisualEffectMaterialSidebar`).
    #[doc(alias = "NSVisualEffectMaterialSidebar")]
    Sidebar,
    /// Material used in inline header or footer views (`NSVisualEffectMaterialHeaderView`).
    #[doc(alias = "NSVisualEffectMaterialHeaderView")]
    HeaderView,
    /// Material used as the background of sheet windows (`NSVisualEffectMaterialSheet`).
    #[doc(alias = "NSVisualEffectMaterialSheet")]
    Sheet,
    /// Material used by opaque window backgrounds (`NSVisualEffectMaterialWindowBackground`).
    #[doc(alias = "NSVisualEffectMaterialWindowBackground")]
    WindowBackground,
    /// Material used as the background of HUD windows (`NSVisualEffectMaterialHUDWindow`).
    #[doc(alias = "NSVisualEffectMaterialHUDWindow")]
    HudWindow,
    /// Material used as the background of full-screen modal UI (`NSVisualEffectMaterialFullScreenUI`).
    #[doc(alias = "NSVisualEffectMaterialFullScreenUI")]
    FullScreenUi,
    /// Material used as the background of tooltips (`NSVisualEffectMaterialToolTip`).
    #[doc(alias = "NSVisualEffectMaterialToolTip")]
    ToolTip,
    /// Material used as the background of content views (`NSVisualEffectMaterialContentBackground`).
    #[doc(alias = "NSVisualEffectMaterialContentBackground")]
    ContentBackground,
    /// Material used under window backgrounds (`NSVisualEffectMaterialUnderWindowBackground`).
    #[doc(alias = "NSVisualEffectMaterialUnderWindowBackground")]
    UnderWindowBackground,
    /// Material used behind document pages (`NSVisualEffectMaterialUnderPageBackground`).
    #[doc(alias = "NSVisualEffectMaterialUnderPageBackground")]
    UnderPageBackground,
}

impl MacVisualEffectMaterial {
    /// Raw AppKit `NSVisualEffectMaterial` (`NSInteger`) enum code.
    pub const fn to_raw(self) -> isize {
        match self {
            Self::Titlebar => 3,
            Self::Selection => 4,
            Self::Menu => 5,
            Self::Popover => 6,
            Self::Sidebar => 7,
            Self::HeaderView => 10,
            Self::Sheet => 11,
            Self::WindowBackground => 12,
            Self::HudWindow => 13,
            Self::FullScreenUi => 15,
            Self::ToolTip => 17,
            Self::ContentBackground => 18,
            Self::UnderWindowBackground => 21,
            Self::UnderPageBackground => 22,
        }
    }
}

#[cfg(target_os = "macos")]
const _: () = {
    use rune_objc::app_kit::NSVisualEffectMaterial as Raw;
    assert!(MacVisualEffectMaterial::Titlebar.to_raw() == Raw::Titlebar.0);
    assert!(MacVisualEffectMaterial::Selection.to_raw() == Raw::Selection.0);
    assert!(MacVisualEffectMaterial::Menu.to_raw() == Raw::Menu.0);
    assert!(MacVisualEffectMaterial::Popover.to_raw() == Raw::Popover.0);
    assert!(MacVisualEffectMaterial::Sidebar.to_raw() == Raw::Sidebar.0);
    assert!(MacVisualEffectMaterial::HeaderView.to_raw() == Raw::HeaderView.0);
    assert!(MacVisualEffectMaterial::Sheet.to_raw() == Raw::Sheet.0);
    assert!(MacVisualEffectMaterial::WindowBackground.to_raw() == Raw::WindowBackground.0);
    assert!(MacVisualEffectMaterial::HudWindow.to_raw() == Raw::HUDWindow.0);
    assert!(MacVisualEffectMaterial::FullScreenUi.to_raw() == Raw::FullScreenUI.0);
    assert!(MacVisualEffectMaterial::ToolTip.to_raw() == Raw::ToolTip.0);
    assert!(MacVisualEffectMaterial::ContentBackground.to_raw() == Raw::ContentBackground.0);
    assert!(
        MacVisualEffectMaterial::UnderWindowBackground.to_raw() == Raw::UnderWindowBackground.0
    );
    assert!(MacVisualEffectMaterial::UnderPageBackground.to_raw() == Raw::UnderPageBackground.0);
};

/// Optional per-element appearance overrides for
/// [`El::system_material_with`](crate::El::system_material_with).
///
/// Every field defaults to `None`, leaving the platform preset unchanged:
/// - **macOS (`NSVisualEffectView`)**:
///   - [`Self::macos_material`]: override the `NSVisualEffectMaterial` preset (for example
///     [`MacVisualEffectMaterial::HudWindow`] or [`MacVisualEffectMaterial::FullScreenUi`]).
///   - [`Self::fade_x`] and [`Self::fade_y`]: linearly fade the native material's opacity across
///     X (left to right) and/or Y (top to bottom) via a 16-bit `maskImage` while preserving the
///     view's corner radius and continuous corner curve.
/// - **Windows 11 (`windows-system-material`)**:
///   - [`Self::tint`]: optional RGB tint colour (alpha ignored); unset keeps the active
///     `(SystemMaterial, dark)` WinUI 3 light/dark theme colour automatically.
///   - [`Self::tint_opacity`]: Color/Tint blend pass opacity (`0.0..=1.0`).
///   - [`Self::luminosity_opacity`]: Luminosity blend pass opacity (`0.0..=1.0`).
///   - [`Self::saturation`]: backdrop colour saturation multiplier (`0.0` = monochrome, `1.0` =
///     unchanged, `> 1.0` = saturation boost such as `1.5`–`1.8`, clamped to `0.0..=4.0`).
///
/// Platforms (or macOS Liquid Glass `NSGlassEffectView`) that cannot honour a field ignore it.
///
/// ```
/// use rune::{Color, MacVisualEffectMaterial, MaterialParams};
///
/// const GLASS_LOOK: MaterialParams = MaterialParams::new()
///     .luminosity_opacity(0.70)
///     .tint_opacity(0.08)
///     .saturation(1.6)
///     .macos_material(MacVisualEffectMaterial::HudWindow)
///     .fade_x(1.0, 0.0);
/// assert_eq!(GLASS_LOOK.get_luminosity_opacity(), Some(0.70));
/// assert_eq!(GLASS_LOOK.get_tint_opacity(), Some(0.08));
/// assert_eq!(GLASS_LOOK.get_saturation(), Some(1.6));
/// assert_eq!(GLASS_LOOK.get_macos_material(), Some(MacVisualEffectMaterial::HudWindow));
/// assert_eq!(GLASS_LOOK.get_fade_x(), Some((1.0, 0.0)));
/// assert_eq!(GLASS_LOOK.get_fade_y(), None);
/// assert_eq!(GLASS_LOOK.get_tint(), None);
///
/// let tinted = GLASS_LOOK.tint(Color { r: 0.1, g: 0.2, b: 0.4, a: 1.0 });
/// assert!(tinted.get_tint().is_some());
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MaterialParams {
    pub(crate) tint: Option<Color>,
    pub(crate) tint_opacity: Option<f32>,
    pub(crate) luminosity_opacity: Option<f32>,
    pub(crate) saturation: Option<f32>,
    pub(crate) macos_material: Option<MacVisualEffectMaterial>,
    pub(crate) fade_x: Option<(f32, f32)>,
    pub(crate) fade_y: Option<(f32, f32)>,
    pub(crate) blur: Option<f32>,
    pub(crate) brightness: Option<f32>,
    pub(crate) lift: Option<f32>,
    pub(crate) highlights: Option<f32>,
    pub(crate) shadows: Option<f32>,
}

impl MaterialParams {
    /// Empty overrides: keep every platform preset's default material, mask, tint, luminosity,
    /// saturation, blur, brightness, lift, highlights, and shadows.
    pub const fn new() -> Self {
        Self {
            tint: None,
            tint_opacity: None,
            luminosity_opacity: None,
            saturation: None,
            macos_material: None,
            fade_x: None,
            fade_y: None,
            blur: None,
            brightness: None,
            lift: None,
            highlights: None,
            shadows: None,
        }
    }

    /// Override the material's RGB tint colour (alpha is ignored; control blend strengths with
    /// [`Self::tint_opacity`] and [`Self::luminosity_opacity`]). Leaving this unset keeps each
    /// [`SystemMaterial`] preset's light/dark theme colour automatically.
    pub const fn tint(mut self, color: Color) -> Self {
        self.tint = Some(color);
        self
    }

    /// Override the Color/Tint blend pass opacity (`0.0..=1.0`; non-finite clears the override).
    pub const fn tint_opacity(mut self, opacity: f32) -> Self {
        self.tint_opacity = clamp_param(opacity, 1.0);
        self
    }

    /// Override the Luminosity blend pass opacity (`0.0..=1.0`; non-finite clears the override).
    pub const fn luminosity_opacity(mut self, opacity: f32) -> Self {
        self.luminosity_opacity = clamp_param(opacity, 1.0);
        self
    }

    /// Adjust backdrop colour saturation (`0.0` = monochrome, `1.0` = unchanged backdrop,
    /// `> 1.0` = over-saturated boost such as `1.5`–`1.8`, clamped to `0.0..=4.0`; non-finite
    /// clears the override).
    pub const fn saturation(mut self, saturation: f32) -> Self {
        self.saturation = clamp_param(saturation, MAX_MATERIAL_SATURATION);
        self
    }

    /// Override the macOS `NSVisualEffectMaterial` preset for `NSVisualEffectView`-backed elements.
    /// Ignored on `NSGlassEffectView` and non-macOS platforms.
    pub const fn macos_material(mut self, material: MacVisualEffectMaterial) -> Self {
        self.macos_material = Some(material);
        self
    }

    /// Linearly fade the material's opacity across X from `left` to `right` (`0.0..=1.0`).
    ///
    /// Endpoints are clamped to `0.0..=1.0`, `-0.0` is normalized to `+0.0`, non-finite values on
    /// either endpoint clear the horizontal fade, and `(1.0, 1.0)` canonicalizes to `None` so no
    /// mask image is allocated.
    pub const fn fade_x(mut self, left: f32, right: f32) -> Self {
        self.fade_x = sanitize_fade(left, right);
        self
    }

    /// Linearly fade the material's opacity across Y from `top` to `bottom` (`0.0..=1.0`).
    ///
    /// Endpoints are clamped to `0.0..=1.0`, `-0.0` is normalized to `+0.0`, non-finite values on
    /// either endpoint clear the vertical fade, and `(1.0, 1.0)` canonicalizes to `None` so no
    /// mask image is allocated.
    pub const fn fade_y(mut self, top: f32, bottom: f32) -> Self {
        self.fade_y = sanitize_fade(top, bottom);
        self
    }

    /// Override the backdrop Gaussian blur radius in window points (`0.0..=128.0`; `0.0` disables
    /// blur, non-finite clears the override). Applied on macOS [`SystemMaterial::Backdrop`] when
    /// the `macos-backdrop` feature is enabled.
    pub const fn blur(mut self, pts: f32) -> Self {
        self.blur = clamp_param(pts, MAX_MATERIAL_BLUR);
        self
    }

    /// Override the backdrop RGB brightness gain (`0.0..=4.0`; `1.0` = unchanged, `< 1.0` darkens,
    /// `> 1.0` brightens; non-finite clears the override). Applied on macOS
    /// [`SystemMaterial::Backdrop`] when the `macos-backdrop` feature is enabled.
    pub const fn brightness(mut self, gain: f32) -> Self {
        self.brightness = clamp_param(gain, MAX_MATERIAL_BRIGHTNESS);
        self
    }

    /// Override the additive RGB lift offset (`-1.0..=1.0`; `0.0` = unchanged, positive lifts
    /// shadows, negative deepens; non-finite clears the override). Applied on macOS
    /// [`SystemMaterial::Backdrop`] when the `macos-backdrop` feature is enabled.
    pub const fn lift(mut self, offset: f32) -> Self {
        self.lift = clamp_signed(offset, -1.0, 1.0);
        self
    }

    /// Override the highlight roll-off ceiling (`0.0..=1.0`; `1.0` = unclamped full white,
    /// `< 1.0` compresses bright highlights; non-finite clears the override). Applied on macOS
    /// [`SystemMaterial::Backdrop`] when the `macos-backdrop` feature is enabled.
    pub const fn highlights(mut self, ceiling: f32) -> Self {
        self.highlights = clamp_param(ceiling, 1.0);
        self
    }

    /// Override the shadow roll-off floor (`0.0..=1.0`; `0.0` = unclamped pure black,
    /// `> 0.0` lifts deep shadows; non-finite clears the override). Applied on macOS
    /// [`SystemMaterial::Backdrop`] when the `macos-backdrop` feature is enabled.
    pub const fn shadows(mut self, floor: f32) -> Self {
        self.shadows = clamp_param(floor, 1.0);
        self
    }

    /// Configured RGB tint colour override, or `None` to keep the platform preset's theme colour.
    pub const fn get_tint(&self) -> Option<Color> {
        self.tint
    }

    /// Configured Color/Tint opacity override in `0.0..=1.0`, or `None` for the preset default.
    pub const fn get_tint_opacity(&self) -> Option<f32> {
        self.tint_opacity
    }

    /// Configured Luminosity opacity override in `0.0..=1.0`, or `None` for the preset default.
    pub const fn get_luminosity_opacity(&self) -> Option<f32> {
        self.luminosity_opacity
    }

    /// Configured backdrop saturation multiplier in `0.0..=4.0`, or `None` for unchanged (`1.0`).
    pub const fn get_saturation(&self) -> Option<f32> {
        self.saturation
    }

    /// Configured macOS `NSVisualEffectMaterial` override, or `None` for the preset default.
    pub const fn get_macos_material(&self) -> Option<MacVisualEffectMaterial> {
        self.macos_material
    }

    /// Configured horizontal opacity fade `(left, right)` in `0.0..=1.0`, or `None` when unmasked.
    pub const fn get_fade_x(&self) -> Option<(f32, f32)> {
        self.fade_x
    }

    /// Configured vertical opacity fade `(top, bottom)` in `0.0..=1.0`, or `None` when unmasked.
    pub const fn get_fade_y(&self) -> Option<(f32, f32)> {
        self.fade_y
    }

    /// Configured backdrop blur radius in points (`0.0..=128.0`), or `None` for the default.
    pub const fn get_blur(&self) -> Option<f32> {
        self.blur
    }

    /// Configured backdrop brightness gain (`0.0..=4.0`), or `None` for unchanged (`1.0`).
    pub const fn get_brightness(&self) -> Option<f32> {
        self.brightness
    }

    /// Configured additive RGB lift offset (`-1.0..=1.0`), or `None` for unchanged (`0.0`).
    pub const fn get_lift(&self) -> Option<f32> {
        self.lift
    }

    /// Configured highlight ceiling (`0.0..=1.0`), or `None` for unclamped (`1.0`).
    pub const fn get_highlights(&self) -> Option<f32> {
        self.highlights
    }

    /// Configured shadow floor (`0.0..=1.0`), or `None` for unclamped (`0.0`).
    pub const fn get_shadows(&self) -> Option<f32> {
        self.shadows
    }

    /// Quantized 16-bit mask cache key for active fades, or `None` when no fade is active.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    pub(crate) const fn fade_mask_key(&self) -> Option<FadeMaskKey> {
        FadeMaskKey::from_params(*self)
    }
}

/// AppKit `NSVisualEffectView` `(material, blendingMode, state)` for non-Glass materials:
/// - `blendingMode`: `NSVisualEffectBlendingModeBehindWindow` (`0`).
/// - `state`: `FollowsWindowActiveState` (`0`) for `Sidebar`, `Active` (`1`) otherwise.
/// - `material`: [`MaterialParams::macos_material`] when set; otherwise
///   `NSVisualEffectMaterialSidebar` (`7`) for `Sidebar` and `NSVisualEffectMaterialPopover` (`6`)
///   for `Popover` and non-Glass fallbacks.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) const fn visual_effect_config(
    material: SystemMaterial,
    params: MaterialParams,
) -> (isize, isize, isize) {
    let (default_code, state) = match material {
        SystemMaterial::Sidebar => (MacVisualEffectMaterial::Sidebar.to_raw(), 0),
        _ => (MacVisualEffectMaterial::Popover.to_raw(), 1),
    };
    let ve_material = match params.macos_material {
        Some(override_material) => override_material.to_raw(),
        None => default_code,
    };
    (ve_material, 0, state)
}

#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
const fn quantize_fade(v: f32) -> u16 {
    let clamped = if v <= 0.0 {
        0.0
    } else if v >= 1.0 {
        1.0
    } else {
        v
    };
    (clamped * 65535.0 + 0.5) as u16
}

/// 16-bit quantized fade ramp endpoints `(left, right, top, bottom)` identifying a unique mask
/// image. Every endpoint is in `0..=65535`, and at least one endpoint is `< 65535`.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FadeMaskKey {
    pub(crate) left: u16,
    pub(crate) right: u16,
    pub(crate) top: u16,
    pub(crate) bottom: u16,
}

#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
impl FadeMaskKey {
    pub(crate) const fn from_params(params: MaterialParams) -> Option<Self> {
        let (left, right) = match params.fade_x {
            Some((l, r)) => (quantize_fade(l), quantize_fade(r)),
            None => (u16::MAX, u16::MAX),
        };
        let (top, bottom) = match params.fade_y {
            Some((t, b)) => (quantize_fade(t), quantize_fade(b)),
            None => (u16::MAX, u16::MAX),
        };
        if left == u16::MAX && right == u16::MAX && top == u16::MAX && bottom == u16::MAX {
            None
        } else {
            Some(Self { left, right, top, bottom })
        }
    }
}

/// Builds a 16-bit premultiplied `DeviceGray` + alpha (`[gray_u16_le, alpha_u16_le]`,
/// `gray == alpha`) ramp buffer for `key`:
/// - X-only fade: `1024 × 1` (`4 KiB`).
/// - Y-only fade: `1 × 1024` (`4 KiB`).
/// - 2D fade: `128 × 128` (`64 KiB`), multiplicative `lerp(left, right, u) * lerp(top, bottom, v)`.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn build_fade_mask_pixels(key: FadeMaskKey) -> (usize, usize, Vec<u8>) {
    let x_identity = key.left == u16::MAX && key.right == u16::MAX;
    let y_identity = key.top == u16::MAX && key.bottom == u16::MAX;
    let (width, height) = if y_identity {
        (FADE_MASK_1D_LEN, 1)
    } else if x_identity {
        (1, FADE_MASK_1D_LEN)
    } else {
        (FADE_MASK_2D_LEN, FADE_MASK_2D_LEN)
    };
    let left = f64::from(key.left) / 65535.0;
    let right = f64::from(key.right) / 65535.0;
    let top = f64::from(key.top) / 65535.0;
    let bottom = f64::from(key.bottom) / 65535.0;

    let mut bytes = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        let v = if height <= 1 { 0.0 } else { y as f64 / (height - 1) as f64 };
        let ay = top + (bottom - top) * v;
        for x in 0..width {
            let u = if width <= 1 { 0.0 } else { x as f64 / (width - 1) as f64 };
            let ax = left + (right - left) * u;
            let alpha = (ax * ay).clamp(0.0, 1.0);
            let sample = (alpha * 65535.0 + 0.5) as u16;
            let le = sample.to_le_bytes();
            bytes.extend_from_slice(&le);
            bytes.extend_from_slice(&le);
        }
    }
    (width, height, bytes)
}

/// Bounded FIFO cache for fade masks, capped by both entry count ([`MAX_MASK_CACHE_ENTRIES`]) and
/// decoded pixel bytes ([`MAX_MASK_CACHE_BYTES`]).
#[cfg(any(test, target_os = "macos"))]
pub(crate) struct BoundedMaskCache<V> {
    entries: Vec<(FadeMaskKey, usize, V)>,
    total_bytes: usize,
}

#[cfg(any(test, target_os = "macos"))]
impl<V> BoundedMaskCache<V> {
    pub(crate) const fn new() -> Self {
        Self { entries: Vec::new(), total_bytes: 0 }
    }

    pub(crate) fn get_or_insert_with<F>(&mut self, key: FadeMaskKey, build: F) -> Option<&V>
    where
        F: FnOnce(FadeMaskKey) -> Option<(usize, V)>,
    {
        if let Some(pos) = self.entries.iter().position(|(k, _, _)| *k == key) {
            return Some(&self.entries[pos].2);
        }
        let (bytes, value) = build(key)?;
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_MASK_CACHE_ENTRIES
                || self.total_bytes.saturating_add(bytes) > MAX_MASK_CACHE_BYTES)
        {
            let (_, evicted, _) = self.entries.remove(0);
            self.total_bytes = self.total_bytes.saturating_sub(evicted);
        }
        self.entries.push((key, bytes, value));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.last().map(|(_, _, v)| v)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, key: FadeMaskKey) -> bool {
        self.entries.iter().any(|(k, _, _)| *k == key)
    }
}

/// Resolved per-slot filter parameters for [`SystemMaterial::Backdrop`].
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BackdropConfig {
    pub(crate) blur: f32,
    pub(crate) saturation: f32,
    pub(crate) brightness: f32,
    pub(crate) lift: f32,
    pub(crate) highlights: f32,
    pub(crate) shadows: f32,
}

#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
impl BackdropConfig {
    pub(crate) const fn from_params(params: MaterialParams) -> Self {
        Self {
            blur: match params.blur { Some(v) => v, None => DEFAULT_BACKDROP_BLUR },
            saturation: match params.saturation { Some(v) => v, None => 1.0 },
            brightness: match params.brightness { Some(v) => v, None => 1.0 },
            lift: match params.lift { Some(v) => v, None => 0.0 },
            highlights: match params.highlights { Some(v) => v, None => 1.0 },
            shadows: match params.shadows { Some(v) => v, None => 0.0 },
        }
    }

    /// Whether `config` requests selective highlight or shadow roll-off filters.
    pub(crate) fn needs_tone_filters(self) -> bool {
        self.highlights < 1.0 - 1e-6 || self.shadows > 1e-6
    }
}

/// Row-major 4×5 `CAColorMatrix` (`m11..m15, m21..m25, m31..m35, m41..m45`) for QuartzCore's
/// `colorMatrix` filter.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BackdropColorMatrix(pub(crate) [f32; 20]);

/// Builds the combined Rec. 709 saturation, brightness gain, and additive lift `colorMatrix`
/// for `config`, or `None` when all three are identity (`saturation == 1`, `brightness == 1`,
/// `lift == 0`).
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
pub(crate) fn backdrop_color_matrix(config: BackdropConfig) -> Option<BackdropColorMatrix> {
    let s = config.saturation;
    let g = config.brightness;
    let l = config.lift;
    if (s - 1.0).abs() <= 1e-6 && (g - 1.0).abs() <= 1e-6 && l.abs() <= 1e-6 {
        return None;
    }
    let inv = 1.0 - s;
    let sr = inv * BACKDROP_LUMA_R;
    let sg = inv * BACKDROP_LUMA_G;
    let sb = inv * BACKDROP_LUMA_B;
    Some(BackdropColorMatrix([
        g * (sr + s), g * sg,       g * sb,       0.0, l,
        g * sr,       g * (sg + s), g * sb,       0.0, l,
        g * sr,       g * sg,       g * (sb + s), 0.0, l,
        0.0,          0.0,          0.0,          1.0, 0.0,
    ]))
}

/// One declarative stage in a [`SystemMaterial::Backdrop`] QuartzCore `CAFilter` chain.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BackdropFilterSpec {
    /// Gaussian blur (`gaussianBlur`, `inputRadius` in window points, `inputNormalizeEdges`).
    GaussianBlur { radius: f32 },
    /// Rec. 709 saturation, brightness gain, and additive lift (`colorMatrix`).
    ColorMatrix(BackdropColorMatrix),
    /// Selective luminance peak compression (`compressLuminance`, `inputAmount` in `0.0..=1.0`)
    /// rolling off highlights without linearly scaling dark regions.
    CompressLuminance { amount: f32 },
    /// Colour inversion (`colorInvert`) used to sandwich `CompressLuminance` around the shadow
    /// end so deep shadows lift without blowing out highlights.
    ColorInvert,
}

/// Builds the ordered QuartzCore filter chain for `config`:
/// 1. `GaussianBlur` when `blur > 0`.
/// 2. Rec. 709 `ColorMatrix` strictly for `saturation` + `brightness` + `lift` when non-identity.
/// 3. Selective `highlights` roll-off via `CompressLuminance { amount: 1.0 - highlights }`.
/// 4. Selective `shadows` lift via the `ColorInvert` -> `CompressLuminance { amount: shadows }`
///    -> `ColorInvert` sandwich.
#[cfg_attr(not(any(test, all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
pub(crate) fn backdrop_filter_plan(config: BackdropConfig) -> Vec<BackdropFilterSpec> {
    let mut specs = Vec::with_capacity(6);
    if config.blur > 0.0 {
        specs.push(BackdropFilterSpec::GaussianBlur { radius: config.blur });
    }
    if let Some(mat) = backdrop_color_matrix(config) {
        specs.push(BackdropFilterSpec::ColorMatrix(mat));
    }
    let hi_amount = (1.0 - config.highlights.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    if hi_amount > 1e-6 {
        specs.push(BackdropFilterSpec::CompressLuminance { amount: hi_amount });
    }
    let sh_amount = config.shadows.clamp(0.0, 1.0);
    if sh_amount > 1e-6 {
        specs.push(BackdropFilterSpec::ColorInvert);
        specs.push(BackdropFilterSpec::CompressLuminance { amount: sh_amount });
        specs.push(BackdropFilterSpec::ColorInvert);
    }
    specs
}

/// Edge-trim tolerance in window points matching `native_view::cutout::CLIP_EDGE_EPS`.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
const BACKDROP_CLIP_EDGE_EPS: f64 = 0.01;

/// Computes the union-aware [`ClipMask`] punched out of `lower_rect` (`[x, y, w, h]` in window
/// points) by higher paint-order `Backdrop` draws `(rect, radius, alpha)` whose interior strictly
/// intersects `lower_rect`.
///
/// Reuses `native_view::cutout::ClipMask`: pairwise-disjoint cutouts use even-odd rounded rects,
/// while overlapping upper cutouts decompose via exact boolean rectangle subtraction
/// (`MaskPlan::DisjointVisibleRects`, non-zero fill) so overlapping upper backdrops never cancel
/// under even-odd parity and re-expose the lower backdrop.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn compute_backdrop_mask(
    lower_rect: [f64; 4],
    upper_backdrops: &[([f64; 4], f64, f64)],
) -> ClipMask {
    let [lx, ly, lw, lh] = lower_rect;
    if lw <= 0.0 || lh <= 0.0 || upper_backdrops.is_empty() {
        return ClipMask::default();
    }
    let mut cutouts = Vec::with_capacity(upper_backdrops.len());
    for &([ux, uy, uw, uh], ur, alpha) in upper_backdrops {
        if alpha <= 0.0 || uw <= 0.0 || uh <= 0.0 {
            continue;
        }
        let raw_x0 = ux - lx;
        let raw_y0 = uy - ly;
        let raw_x1 = raw_x0 + uw;
        let raw_y1 = raw_y0 + uh;
        if !raw_x0.is_finite() || !raw_y0.is_finite() || !raw_x1.is_finite() || !raw_y1.is_finite()
        {
            continue;
        }
        let x0 = raw_x0.max(0.0);
        let y0 = raw_y0.max(0.0);
        let x1 = raw_x1.min(lw);
        let y1 = raw_y1.min(lh);
        let w = x1 - x0;
        let h = y1 - y0;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let clip_l = x0 > raw_x0 + BACKDROP_CLIP_EDGE_EPS;
        let clip_t = y0 > raw_y0 + BACKDROP_CLIP_EDGE_EPS;
        let clip_r = x1 < raw_x1 - BACKDROP_CLIP_EDGE_EPS;
        let clip_b = y1 < raw_y1 - BACKDROP_CLIP_EDGE_EPS;
        let base_r = if ur.is_finite() { ur.max(0.0).min(uw.min(uh) * 0.5) } else { 0.0 };
        let mut radii = [
            if clip_l || clip_t { 0.0 } else { base_r },
            if clip_r || clip_t { 0.0 } else { base_r },
            if clip_r || clip_b { 0.0 } else { base_r },
            if clip_l || clip_b { 0.0 } else { base_r },
        ];
        let mut f = 1.0_f64;
        for (sum, span) in [
            (radii[0] + radii[1], w),
            (radii[3] + radii[2], w),
            (radii[0] + radii[3], h),
            (radii[1] + radii[2], h),
        ] {
            if sum > span && sum > 0.0 {
                f = f.min(span / sum);
            }
        }
        if f < 1.0 {
            radii = radii.map(|v| v * f);
        }
        cutouts.push(ClipCutout { rect: [x0, y0, w, h], radii });
    }
    ClipMask::new(lw, lh, cutouts)
}

/// Deterministic digest of a backdrop slot's resolved [`ClipMask`] (`0` when [`MaskPlan::None`]).
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn backdrop_mask_digest(mask: &ClipMask) -> u64 {
    if matches!(mask.plan, MaskPlan::None) {
        return 0;
    }
    #[inline]
    fn mix_u64(h: &mut u64, v: u64) {
        *h ^= v;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    #[inline]
    fn mix_f64(h: &mut u64, v: f64) {
        mix_u64(h, if v == 0.0 { 0.0f64.to_bits() } else { v.to_bits() });
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    match &mask.plan {
        MaskPlan::None => return 0,
        MaskPlan::FullyOccluded => mix_u64(&mut h, 1),
        MaskPlan::EvenOddCutouts => {
            mix_u64(&mut h, 2);
            for c in &mask.cutouts {
                for v in c.rect.into_iter().chain(c.radii) {
                    mix_f64(&mut h, v);
                }
            }
        }
        MaskPlan::DisjointVisibleRects(rects) => {
            mix_u64(&mut h, 3);
            for r in rects {
                for v in *r {
                    mix_f64(&mut h, v);
                }
            }
        }
    }
    if h == 0 { 1 } else { h }
}
