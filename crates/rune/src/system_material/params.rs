//! Per-element system material appearance overrides (`MaterialParams`), macOS
//! `NSVisualEffectMaterial` presets (`MacVisualEffectMaterial`), and 16-bit fade-mask pixel
//! generation for macOS `NSVisualEffectView.maskImage`.

use super::SystemMaterial;
use crate::Color;

/// Maximum backdrop saturation multiplier supported by [`MaterialParams::saturation`].
pub(crate) const MAX_MATERIAL_SATURATION: f32 = 4.0;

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
    use objc2_app_kit::NSVisualEffectMaterial as Raw;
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
}

impl MaterialParams {
    /// Empty overrides: keep every platform preset's default material, mask, tint, luminosity, and
    /// saturation.
    pub const fn new() -> Self {
        Self {
            tint: None,
            tint_opacity: None,
            luminosity_opacity: None,
            saturation: None,
            macos_material: None,
            fade_x: None,
            fade_y: None,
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