//! Color-space (ITU-T H.273 / CICP) and static HDR metadata types for
//! [`VideoStreamInfo`](super::VideoStreamInfo).

#![forbid(unsafe_code)]

#[cfg(doc)]
use super::VideoStreamInfo;

/// Color-space signaling for a [`VideoStreamInfo`], aligned with ITU-T H.273 (CICP).
///
/// Unspecified values (such as CICP code point `2`) are represented as `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct VideoColorInfo {
    /// Color primaries (ITU-T H.273 Table 2).
    pub primaries: Option<ColorPrimaries>,
    /// Transfer characteristics / OETF / EOTF (ITU-T H.273 Table 3).
    pub transfer: Option<ColorTransfer>,
    /// YCbCr / RGB matrix coefficients (ITU-T H.273 Table 4).
    pub matrix: Option<MatrixCoefficients>,
    /// Video sample quantization range (limited/studio vs full).
    pub range: Option<ColorRange>,
    /// Raw ITU-T H.273 color-primaries code point when known and not unspecified (`2`).
    pub primaries_code: Option<u16>,
    /// Raw ITU-T H.273 transfer-characteristics code point when known and not unspecified (`2`).
    pub transfer_code: Option<u16>,
    /// Raw ITU-T H.273 matrix-coefficients code point when known and not unspecified (`2`).
    pub matrix_code: Option<u16>,
}

impl VideoColorInfo {
    /// Builds a [`VideoColorInfo`] from raw ITU-T H.273 (CICP) code points and an optional range.
    #[must_use]
    pub const fn from_cicp(
        primaries: u16,
        transfer: u16,
        matrix: u16,
        range: Option<ColorRange>,
    ) -> Self {
        let p = ColorPrimaries::from_cicp(primaries);
        let t = ColorTransfer::from_cicp(transfer);
        let m = MatrixCoefficients::from_cicp(matrix);
        Self {
            primaries: p,
            transfer: t,
            matrix: m,
            range,
            primaries_code: if p.is_some() { Some(primaries) } else { None },
            transfer_code: if t.is_some() { Some(transfer) } else { None },
            matrix_code: if m.is_some() { Some(matrix) } else { None },
        }
    }

    /// Returns `true` when [`transfer`](Self::transfer) is PQ (SMPTE ST 2084) or HLG.
    #[must_use]
    pub const fn is_hdr_transfer(&self) -> bool {
        match self.transfer {
            Some(t) => t.is_hdr(),
            None => false,
        }
    }

    /// Returns `true` when no color field is populated.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.primaries.is_none()
            && self.transfer.is_none()
            && self.matrix.is_none()
            && self.range.is_none()
    }

    pub(in crate::video) fn set_primaries(&mut self, p: ColorPrimaries) {
        self.primaries = Some(p);
        self.primaries_code = Some(p.to_cicp());
    }

    pub(in crate::video) fn set_transfer(&mut self, t: ColorTransfer) {
        self.transfer = Some(t);
        self.transfer_code = Some(t.to_cicp());
    }

    pub(in crate::video) fn set_matrix(&mut self, m: MatrixCoefficients) {
        self.matrix = Some(m);
        self.matrix_code = Some(m.to_cicp());
    }

    pub(in crate::video) fn merge_from(&mut self, other: &Self) {
        if self.primaries.is_none() {
            self.primaries = other.primaries;
            self.primaries_code = other.primaries_code.or_else(|| other.primaries.map(ColorPrimaries::to_cicp));
        }
        if self.transfer.is_none() {
            self.transfer = other.transfer;
            self.transfer_code = other.transfer_code.or_else(|| other.transfer.map(ColorTransfer::to_cicp));
        }
        if self.matrix.is_none() {
            self.matrix = other.matrix;
            self.matrix_code = other.matrix_code.or_else(|| other.matrix.map(MatrixCoefficients::to_cicp));
        }
        if self.range.is_none() {
            self.range = other.range;
        }
    }
}

/// ITU-T H.273 Table 2 color primaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColorPrimaries {
    /// ITU-R BT.709 / sRGB (CICP 1).
    Bt709,
    /// ITU-R BT.470 System M (CICP 4).
    Bt470M,
    /// ITU-R BT.470 System B/G / BT.601 625-line (CICP 5).
    Bt470Bg,
    /// ITU-R BT.601 525-line / SMPTE 170M (CICP 6).
    Bt601,
    /// SMPTE 240M (CICP 7).
    Smpte240M,
    /// Generic film (CICP 8).
    Film,
    /// ITU-R BT.2020 / BT.2100 (CICP 9).
    Bt2020,
    /// SMPTE ST 428-1 / CIE 1931 XYZ (CICP 10).
    Xyz,
    /// SMPTE RP 431-2 / DCI-P3 (CICP 11).
    DciP3,
    /// SMPTE EG 432-1 / Display P3 (P3-D65, CICP 12).
    DisplayP3,
    /// EBU Tech 3213-E (CICP 22).
    Ebu3213,
    /// Another non-reserved, non-unspecified ITU-T H.273 code point.
    Other(u16),
}

impl ColorPrimaries {
    /// Converts an ITU-T H.273 Table 2 code point, returning `None` for reserved (`0`, `3`) and
    /// unspecified (`2`).
    #[must_use]
    pub const fn from_cicp(code: u16) -> Option<Self> {
        match code {
            0 | 2 | 3 => None,
            1 => Some(Self::Bt709),
            4 => Some(Self::Bt470M),
            5 => Some(Self::Bt470Bg),
            6 => Some(Self::Bt601),
            7 => Some(Self::Smpte240M),
            8 => Some(Self::Film),
            9 => Some(Self::Bt2020),
            10 => Some(Self::Xyz),
            11 => Some(Self::DciP3),
            12 => Some(Self::DisplayP3),
            22 => Some(Self::Ebu3213),
            other => Some(Self::Other(other)),
        }
    }

    /// Returns the ITU-T H.273 Table 2 code point.
    #[must_use]
    pub const fn to_cicp(self) -> u16 {
        match self {
            Self::Bt709 => 1,
            Self::Bt470M => 4,
            Self::Bt470Bg => 5,
            Self::Bt601 => 6,
            Self::Smpte240M => 7,
            Self::Film => 8,
            Self::Bt2020 => 9,
            Self::Xyz => 10,
            Self::DciP3 => 11,
            Self::DisplayP3 => 12,
            Self::Ebu3213 => 22,
            Self::Other(code) => code,
        }
    }

    /// Returns `true` for wide-gamut primaries (BT.2020, DCI-P3, and Display P3).
    #[must_use]
    pub const fn is_wide_gamut(self) -> bool {
        matches!(self, Self::Bt2020 | Self::DciP3 | Self::DisplayP3)
    }
}

/// ITU-T H.273 Table 3 transfer characteristics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColorTransfer {
    /// ITU-R BT.709 (CICP 1).
    Bt709,
    /// Assumed display gamma 2.2 / BT.470M (CICP 4).
    Gamma22,
    /// Assumed display gamma 2.8 / BT.470BG (CICP 5).
    Gamma28,
    /// ITU-R BT.601 / SMPTE 170M (CICP 6).
    Bt601,
    /// SMPTE 240M (CICP 7).
    Smpte240M,
    /// Linear (CICP 8).
    Linear,
    /// Logarithmic 100:1 (CICP 9).
    Log100,
    /// Logarithmic 100*sqrt(10):1 (CICP 10).
    Log316,
    /// IEC 61966-2-4 (xvYCC, CICP 11).
    Iec61966_2_4,
    /// ITU-R BT.1361 extended gamut (CICP 12).
    Bt1361,
    /// IEC 61966-2-1 sRGB (CICP 13).
    Srgb,
    /// ITU-R BT.2020 10-bit (CICP 14).
    Bt2020_10,
    /// ITU-R BT.2020 12-bit (CICP 15).
    Bt2020_12,
    /// SMPTE ST 2084 Perceptual Quantizer (PQ / HDR10, CICP 16).
    Pq,
    /// SMPTE ST 428-1 (CICP 17).
    Smpte428,
    /// ARIB STD-B67 Hybrid Log-Gamma (HLG, CICP 18).
    Hlg,
    /// Another non-reserved, non-unspecified ITU-T H.273 code point.
    Other(u16),
}

impl ColorTransfer {
    /// Converts an ITU-T H.273 Table 3 code point, returning `None` for reserved (`0`, `3`) and
    /// unspecified (`2`).
    #[must_use]
    pub const fn from_cicp(code: u16) -> Option<Self> {
        match code {
            0 | 2 | 3 => None,
            1 => Some(Self::Bt709),
            4 => Some(Self::Gamma22),
            5 => Some(Self::Gamma28),
            6 => Some(Self::Bt601),
            7 => Some(Self::Smpte240M),
            8 => Some(Self::Linear),
            9 => Some(Self::Log100),
            10 => Some(Self::Log316),
            11 => Some(Self::Iec61966_2_4),
            12 => Some(Self::Bt1361),
            13 => Some(Self::Srgb),
            14 => Some(Self::Bt2020_10),
            15 => Some(Self::Bt2020_12),
            16 => Some(Self::Pq),
            17 => Some(Self::Smpte428),
            18 => Some(Self::Hlg),
            other => Some(Self::Other(other)),
        }
    }

    /// Returns the ITU-T H.273 Table 3 code point.
    #[must_use]
    pub const fn to_cicp(self) -> u16 {
        match self {
            Self::Bt709 => 1,
            Self::Gamma22 => 4,
            Self::Gamma28 => 5,
            Self::Bt601 => 6,
            Self::Smpte240M => 7,
            Self::Linear => 8,
            Self::Log100 => 9,
            Self::Log316 => 10,
            Self::Iec61966_2_4 => 11,
            Self::Bt1361 => 12,
            Self::Srgb => 13,
            Self::Bt2020_10 => 14,
            Self::Bt2020_12 => 15,
            Self::Pq => 16,
            Self::Smpte428 => 17,
            Self::Hlg => 18,
            Self::Other(code) => code,
        }
    }

    /// Returns `true` for HDR transfer curves ([`Self::Pq`] and [`Self::Hlg`]).
    #[must_use]
    pub const fn is_hdr(self) -> bool {
        matches!(self, Self::Pq | Self::Hlg)
    }
}

/// ITU-T H.273 Table 4 matrix coefficients.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MatrixCoefficients {
    /// Identity / GBR / RGB (CICP 0).
    Identity,
    /// ITU-R BT.709 (CICP 1).
    Bt709,
    /// US FCC 73.682 (CICP 4).
    Fcc,
    /// ITU-R BT.470 System B/G (CICP 5).
    Bt470Bg,
    /// ITU-R BT.601 / SMPTE 170M (CICP 6).
    Bt601,
    /// SMPTE 240M (CICP 7).
    Smpte240M,
    /// YCgCo (CICP 8).
    YCgCo,
    /// ITU-R BT.2020 non-constant luminance (CICP 9).
    Bt2020Ncl,
    /// ITU-R BT.2020 constant luminance (CICP 10).
    Bt2020Cl,
    /// SMPTE ST 2085 YDzDx (CICP 11).
    Smpte2085,
    /// Chromaticity-derived non-constant luminance (CICP 12).
    ChromaNcl,
    /// Chromaticity-derived constant luminance (CICP 13).
    ChromaCl,
    /// ITU-R BT.2100 ICtCp (CICP 14).
    ICtCp,
    /// Another non-reserved, non-unspecified ITU-T H.273 code point.
    Other(u16),
}

impl MatrixCoefficients {
    /// Converts an ITU-T H.273 Table 4 code point, returning `None` for unspecified (`2`) and
    /// reserved (`3`). Note that `0` is [`Self::Identity`] (RGB).
    #[must_use]
    pub const fn from_cicp(code: u16) -> Option<Self> {
        match code {
            0 => Some(Self::Identity),
            1 => Some(Self::Bt709),
            2 | 3 => None,
            4 => Some(Self::Fcc),
            5 => Some(Self::Bt470Bg),
            6 => Some(Self::Bt601),
            7 => Some(Self::Smpte240M),
            8 => Some(Self::YCgCo),
            9 => Some(Self::Bt2020Ncl),
            10 => Some(Self::Bt2020Cl),
            11 => Some(Self::Smpte2085),
            12 => Some(Self::ChromaNcl),
            13 => Some(Self::ChromaCl),
            14 => Some(Self::ICtCp),
            other => Some(Self::Other(other)),
        }
    }

    /// Returns the ITU-T H.273 Table 4 code point.
    #[must_use]
    pub const fn to_cicp(self) -> u16 {
        match self {
            Self::Identity => 0,
            Self::Bt709 => 1,
            Self::Fcc => 4,
            Self::Bt470Bg => 5,
            Self::Bt601 => 6,
            Self::Smpte240M => 7,
            Self::YCgCo => 8,
            Self::Bt2020Ncl => 9,
            Self::Bt2020Cl => 10,
            Self::Smpte2085 => 11,
            Self::ChromaNcl => 12,
            Self::ChromaCl => 13,
            Self::ICtCp => 14,
            Self::Other(code) => code,
        }
    }
}

/// Video sample quantization range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ColorRange {
    /// Narrow / studio / broadcast range (for example 16–235 luma in 8-bit).
    Limited,
    /// Full range (for example 0–255 in 8-bit).
    Full,
}

/// Static HDR metadata for a [`VideoStreamInfo`].
///
/// [`hdr10_plus`](Self::hdr10_plus) is reported only when static container headers, caps, or tags
/// signal SMPTE ST 2094-40 (no per-frame SEI/OBU bitstream scanning is performed); it stays `None`
/// when unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct HdrMetadata {
    /// SMPTE ST 2086 mastering display color volume, when present.
    pub mastering_display: Option<MasteringDisplayInfo>,
    /// CTA-861.3 content light level (`MaxCLL` / `MaxFALL`), when present.
    pub content_light_level: Option<ContentLightLevel>,
    /// Whether static container headers, caps, or tags explicitly signal HDR10+ (SMPTE ST 2094-40).
    /// `None` when unknown (per-frame SEI/OBU payloads are not scanned).
    pub hdr10_plus: Option<bool>,
    /// Dolby Vision decoder configuration (`dvcC` / `dvvC` / `dvwC`), when present.
    pub dolby_vision: Option<DolbyVisionInfo>,
}

impl HdrMetadata {
    /// Returns `true` when no HDR metadata field is populated.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.mastering_display.is_none()
            && self.content_light_level.is_none()
            && self.hdr10_plus.is_none()
            && self.dolby_vision.is_none()
    }

    pub(in crate::video) fn merge_from(&mut self, other: &Self) {
        match (&mut self.mastering_display, other.mastering_display) {
            (None, Some(md)) => self.mastering_display = Some(md),
            (Some(dst), Some(src)) => {
                if dst.max_luminance_nits.is_none() {
                    dst.max_luminance_nits = src.max_luminance_nits;
                }
                if dst.min_luminance_nits.is_none() {
                    dst.min_luminance_nits = src.min_luminance_nits;
                }
                if dst.primaries_xy.is_none() {
                    dst.primaries_xy = src.primaries_xy;
                }
                if dst.white_point_xy.is_none() {
                    dst.white_point_xy = src.white_point_xy;
                }
            }
            _ => {}
        }
        match (&mut self.content_light_level, other.content_light_level) {
            (None, Some(cll)) => self.content_light_level = Some(cll),
            (Some(dst), Some(src)) => {
                if dst.max_cll_nits.is_none() {
                    dst.max_cll_nits = src.max_cll_nits;
                }
                if dst.max_fall_nits.is_none() {
                    dst.max_fall_nits = src.max_fall_nits;
                }
            }
            _ => {}
        }
        if self.hdr10_plus.is_none() {
            self.hdr10_plus = other.hdr10_plus;
        }
        if self.dolby_vision.is_none() {
            self.dolby_vision = other.dolby_vision;
        }
    }
}

/// SMPTE ST 2086 mastering display color volume metadata.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct MasteringDisplayInfo {
    /// Peak mastering display luminance in cd/m² (nits).
    pub max_luminance_nits: Option<f64>,
    /// Minimum mastering display luminance in cd/m² (nits).
    pub min_luminance_nits: Option<f64>,
    /// CIE 1931 `(x, y)` chromaticity coordinates of the mastering primaries in `[R, G, B]` order.
    pub primaries_xy: Option<[[f64; 2]; 3]>,
    /// CIE 1931 `(x, y)` chromaticity coordinates of the mastering white point.
    pub white_point_xy: Option<[f64; 2]>,
}

impl MasteringDisplayInfo {
    pub(in crate::video) const fn is_empty(&self) -> bool {
        self.max_luminance_nits.is_none()
            && self.min_luminance_nits.is_none()
            && self.primaries_xy.is_none()
            && self.white_point_xy.is_none()
    }
}

/// CTA-861.3 static content light level metadata (`MaxCLL` and `MaxFALL`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ContentLightLevel {
    /// Maximum Content Light Level (`MaxCLL`) in cd/m² (nits), or `None` when unset (`0`).
    pub max_cll_nits: Option<u16>,
    /// Maximum Frame-Average Light Level (`MaxFALL`) in cd/m² (nits), or `None` when unset (`0`).
    pub max_fall_nits: Option<u16>,
}

/// Dolby Vision decoder configuration record (`dvcC` / `dvvC` / `dvwC`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct DolbyVisionInfo {
    /// Dolby Vision profile (for example `5`, `7`, `8`, `9`, or `10`).
    pub profile: u8,
    /// Dolby Vision level (for example `1..=13`).
    pub level: u8,
    /// Whether the reference processing unit (RPU) is signaled as present.
    pub rpu_present: bool,
    /// Whether an enhancement layer (EL) is signaled as present.
    pub el_present: bool,
    /// Whether a base layer (BL) is signaled as present.
    pub bl_present: bool,
    /// Base-layer signal compatibility ID (for example `1` for HDR10, `2` for SDR, `4` for HLG).
    pub bl_signal_compatibility_id: u8,
}
