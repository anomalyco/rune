#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
use std::collections::VecDeque;

use crate::native_view::cutout::{ClipCutout, ClipMask, MaskPlan};
pub use rune_el::system_material::params::*;


/// Builds a 16-bit premultiplied `DeviceGray` + alpha (`[gray_u16_le, alpha_u16_le]`,
/// `gray == alpha`) ramp buffer for `key`:
/// - X-only fade: `1024 × 1` (`4 KiB`).
/// - Y-only fade: `1 × 1024` (`4 KiB`).
/// - 2D fade: `128 × 128` (`64 KiB`), multiplicative `lerp(left, right, u) * lerp(top, bottom, v)`.
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub fn build_fade_mask_pixels(key: FadeMaskKey) -> (usize, usize, Vec<u8>) {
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
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub struct BoundedMaskCache<V> {
    entries: VecDeque<(FadeMaskKey, usize, V)>,
    total_bytes: usize,
}

#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
impl<V> BoundedMaskCache<V> {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { entries: VecDeque::new(), total_bytes: 0 }
    }

    #[doc(hidden)] pub fn get_or_insert_with<F>(&mut self, key: FadeMaskKey, build: F) -> Option<&V>
    where
        F: FnOnce(FadeMaskKey) -> Option<(usize, V)>,
    {
        if let Some(pos) = self.entries.iter().position(|(k, _, _)| *k == key) {
            return Some(&self.entries[pos].2);
        }
        let (bytes, value) = build(key)?;
        while self.entries.len() >= MAX_MASK_CACHE_ENTRIES
            || self.total_bytes.saturating_add(bytes) > MAX_MASK_CACHE_BYTES
        {
            let Some((_, evicted, _evicted_value)) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted);
        }
        self.entries.push_back((key, bytes, value));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.back().map(|(_, _, v)| v)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn contains(&self, key: FadeMaskKey) -> bool {
        self.entries.iter().any(|(k, _, _)| *k == key)
    }
}

/// Resolved per-slot filter parameters for [`SystemMaterial::Backdrop`](super::SystemMaterial::Backdrop).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct BackdropConfig {
    #[doc(hidden)] pub blur: f32,
    #[doc(hidden)] pub saturation: f32,
    #[doc(hidden)] pub brightness: f32,
    #[doc(hidden)] pub lift: f32,
    #[doc(hidden)] pub highlights: f32,
    #[doc(hidden)] pub shadows: f32,
}

#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
impl BackdropConfig {
    #[doc(hidden)] pub const fn from_params(params: MaterialParams) -> Self {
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
    #[doc(hidden)] pub fn needs_tone_filters(self) -> bool {
        self.highlights < 1.0 - 1e-6 || self.shadows > 1e-6
    }
}

/// Row-major 4×5 `CAColorMatrix` (`m11..m15, m21..m25, m31..m35, m41..m45`) for QuartzCore's
/// `colorMatrix` filter.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct BackdropColorMatrix(#[doc(hidden)] pub [f32; 20]);

/// Builds the combined Rec. 709 saturation, brightness gain, and additive lift `colorMatrix`
/// for `config`, or `None` when all three are identity (`saturation == 1`, `brightness == 1`,
/// `lift == 0`).
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
#[doc(hidden)] pub fn backdrop_color_matrix(config: BackdropConfig) -> Option<BackdropColorMatrix> {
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

/// One declarative stage in a [`SystemMaterial::Backdrop`](super::SystemMaterial::Backdrop) QuartzCore `CAFilter` chain.
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum BackdropFilterSpec {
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
#[cfg_attr(not(any(test, feature = "test-hooks", all(target_os = "macos", feature = "macos-backdrop"))), allow(dead_code))]
#[doc(hidden)] pub fn backdrop_filter_plan(config: BackdropConfig) -> Vec<BackdropFilterSpec> {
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
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
const BACKDROP_CLIP_EDGE_EPS: f64 = 0.01;

/// Computes the union-aware [`ClipMask`] punched out of `lower_rect` (`[x, y, w, h]` in window
/// points) by higher paint-order `Backdrop` draws `(rect, radius, alpha)` whose interior strictly
/// intersects `lower_rect`.
///
/// Reuses `native_view::cutout::ClipMask`: pairwise-disjoint cutouts use even-odd rounded rects,
/// while overlapping upper cutouts decompose via exact boolean rectangle subtraction
/// (`MaskPlan::DisjointVisibleRects`, non-zero fill) so overlapping upper backdrops never cancel
/// under even-odd parity and re-expose the lower backdrop.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn compute_backdrop_mask(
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
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub fn backdrop_mask_digest(mask: &ClipMask) -> u64 {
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

#[cfg(test)]
#[path = "params_deque_tests.rs"]
mod deque_tests;
