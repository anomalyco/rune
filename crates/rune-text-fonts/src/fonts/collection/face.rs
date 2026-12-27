//! Compact 64-byte [`FaceInfo`] descriptor for one registered SFNT face.

use std::ops::RangeInclusive;
use std::sync::Arc;

use rune_text_types::font_types::unicode_ranges_contain;

use super::{AxisInfo, CharmapIndex, SourceId, matching};
use crate::fonts::blob::FontBlob;
use crate::fonts::locale::{Attributes, FontStyle, FontWeight, FontWidth, Synthesis};

pub(super) const STYLE_MASK: u16 = 0x0003;
const STYLE_NORMAL: u16 = 0;
const STYLE_ITALIC: u16 = 1;
const STYLE_OBLIQUE_DEFAULT: u16 = 2;
const STYLE_OBLIQUE_ANGLE: u16 = 3;

const FLAG_IS_VARIABLE: u16 = 1 << 2;
const FLAG_IS_COLOR: u16 = 1 << 3;
const FLAG_CMAP_SYMBOL: u16 = 1 << 4;
const FLAG_CMAP_MAC_ROMAN: u16 = 1 << 5;
const FLAG_AXIS_WGHT: u16 = 1 << 6;
const FLAG_AXIS_WDTH: u16 = 1 << 7;
const FLAG_AXIS_SLNT: u16 = 1 << 8;
const FLAG_AXIS_ITAL: u16 = 1 << 9;
const FLAG_HAS_UNICODE_RANGES: u16 = 1 << 10;

/// Shared, normalized inclusive Unicode code-point ranges attached to a restricted [`FaceInfo`].
pub(super) type SharedUnicodeRanges = Arc<Box<[RangeInclusive<u32>]>>;

/// Compact 64-byte descriptor for one registered SFNT face.
#[derive(Clone, Debug)]
pub struct FaceInfo {
    blob: FontBlob,
    axes: Option<Arc<Box<[AxisInfo]>>>,
    unicode_ranges: Option<SharedUnicodeRanges>,
    index: u32,
    source_id: SourceId,
    charmap_offset: u32,
    pub(super) weight: f32,
    pub(super) width: f32,
    pub(super) flags: u16,
    /// Fixed-point 8.8 signed oblique angle in degrees (`deg * 256.0`, range `-128°..+127.996°`).
    pub(super) oblique_angle_q8: i16,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<FaceInfo>() == 64);

impl FaceInfo {
    pub(super) fn encode_style(style: FontStyle) -> (u16, i16) {
        match style {
            FontStyle::Normal => (STYLE_NORMAL, 0),
            FontStyle::Italic => (STYLE_ITALIC, 0),
            FontStyle::Oblique(None) => (STYLE_OBLIQUE_DEFAULT, 0),
            FontStyle::Oblique(Some(deg)) => {
                let d = if deg.is_finite() { deg.clamp(-127.0, 127.0) } else { 14.0 };
                (STYLE_OBLIQUE_ANGLE, (d * 256.0).round() as i16)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        blob: FontBlob,
        index: u32,
        source_id: SourceId,
        width: FontWidth,
        style: FontStyle,
        weight: FontWeight,
        axes: Option<Arc<[AxisInfo]>>,
        charmap_index: CharmapIndex,
        is_color: bool,
    ) -> Self {
        let (style_bits, oblique_angle_q8) = Self::encode_style(style);
        let mut flags = style_bits;
        let axes = axes.and_then(|axis_arc| {
            if axis_arc.is_empty() {
                return None;
            }
            flags |= FLAG_IS_VARIABLE;
            for a in axis_arc.iter() {
                match &a.tag {
                    b"wght" => flags |= FLAG_AXIS_WGHT,
                    b"wdth" => flags |= FLAG_AXIS_WDTH,
                    b"slnt" => flags |= FLAG_AXIS_SLNT,
                    b"ital" => flags |= FLAG_AXIS_ITAL,
                    _ => {}
                }
            }
            Some(Arc::new(Box::<[AxisInfo]>::from(axis_arc.as_ref())))
        });
        if is_color {
            flags |= FLAG_IS_COLOR;
        }
        if charmap_index.is_symbol {
            flags |= FLAG_CMAP_SYMBOL;
        }
        if charmap_index.is_mac_roman {
            flags |= FLAG_CMAP_MAC_ROMAN;
        }
        Self {
            blob,
            axes,
            unicode_ranges: None,
            index,
            source_id,
            charmap_offset: charmap_index.subtable_offset,
            weight: matching::sanitize_weight_value(weight.value()),
            width: matching::sanitize_width_ratio(width.ratio()),
            flags,
            oblique_angle_q8,
        }
    }

    pub(super) fn with_unicode_ranges(mut self, ranges: Option<SharedUnicodeRanges>) -> Self {
        match ranges {
            Some(r) if !r.is_empty() => {
                self.flags |= FLAG_HAS_UNICODE_RANGES;
                self.unicode_ranges = Some(r);
            }
            _ => {
                self.flags &= !FLAG_HAS_UNICODE_RANGES;
                self.unicode_ranges = None;
            }
        }
        self
    }

    #[inline] pub fn blob(&self) -> &FontBlob { &self.blob }
    #[inline] pub const fn index(&self) -> u32 { self.index }
    #[inline] pub const fn source_id(&self) -> SourceId { self.source_id }
    #[inline] pub const fn weight(&self) -> FontWeight { FontWeight::new(self.weight) }
    #[inline] pub const fn width(&self) -> FontWidth { FontWidth::from_ratio(self.width) }
    #[inline] pub fn axes(&self) -> &[AxisInfo] { self.axes.as_deref().map_or(&[], Box::as_ref) }
    #[inline] pub const fn is_variable(&self) -> bool { (self.flags & FLAG_IS_VARIABLE) != 0 }
    #[inline] pub const fn is_color(&self) -> bool { (self.flags & FLAG_IS_COLOR) != 0 }
    #[inline] pub const fn has_weight_axis(&self) -> bool { (self.flags & FLAG_AXIS_WGHT) != 0 }
    #[inline] pub const fn has_width_axis(&self) -> bool { (self.flags & FLAG_AXIS_WDTH) != 0 }
    #[inline] pub const fn has_slant_axis(&self) -> bool { (self.flags & FLAG_AXIS_SLNT) != 0 }
    #[inline] pub const fn has_italic_axis(&self) -> bool { (self.flags & FLAG_AXIS_ITAL) != 0 }
    #[inline] pub const fn has_unicode_ranges(&self) -> bool { (self.flags & FLAG_HAS_UNICODE_RANGES) != 0 }

    /// Normalized inclusive Unicode ranges restricting this face (empty when unrestricted).
    #[inline]
    pub fn unicode_ranges(&self) -> &[RangeInclusive<u32>] {
        self.unicode_ranges.as_deref().map_or(&[], Box::as_ref)
    }

    /// Whether this face is permitted to serve Unicode code point `cp` (CSS `unicode-range`).
    #[inline]
    pub fn allows_codepoint(&self, cp: u32) -> bool {
        !self.has_unicode_ranges() || unicode_ranges_contain(self.unicode_ranges(), cp)
    }

    /// Whether this face is permitted to serve `ch` (CSS `unicode-range`).
    #[inline]
    pub fn allows_char(&self, ch: char) -> bool {
        self.allows_codepoint(ch as u32)
    }

    pub fn weight_range(&self) -> (f32, f32) {
        self.axes().iter().find(|a| a.tag == *b"wght").map_or((self.weight, self.weight), |a| (a.min, a.max))
    }

    pub fn width_range(&self) -> (f32, f32) {
        self.axes().iter().find(|a| a.tag == *b"wdth").map_or((self.width, self.width), |a| (a.min / 100.0, a.max / 100.0))
    }

    #[inline]
    pub const fn style(&self) -> FontStyle {
        match self.flags & STYLE_MASK {
            STYLE_ITALIC => FontStyle::Italic,
            STYLE_OBLIQUE_DEFAULT => FontStyle::Oblique(None),
            STYLE_OBLIQUE_ANGLE => FontStyle::Oblique(Some(self.oblique_angle_q8 as f32 / 256.0)),
            _ => FontStyle::Normal,
        }
    }

    #[inline]
    pub const fn charmap_index(&self) -> CharmapIndex {
        CharmapIndex {
            subtable_offset: self.charmap_offset,
            is_symbol: (self.flags & FLAG_CMAP_SYMBOL) != 0,
            is_mac_roman: (self.flags & FLAG_CMAP_MAC_ROMAN) != 0,
        }
    }

    #[inline]
    pub fn synthesis(&self, width: FontWidth, style: FontStyle, weight: FontWeight) -> Synthesis {
        matching::compute_synthesis(self, Attributes::new(width, style, weight))
    }
}
