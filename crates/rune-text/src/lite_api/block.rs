//! Block-level paragraph kinds and code-block geometry (shared pure-Rust types).

#[doc(hidden)]
pub const MAX_LIST_LEVEL: u8 = 3;
#[doc(hidden)]
pub const MAX_HEADING_LEVEL: u8 = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Block {
    #[default]
    Paragraph,
    Bullet(u8),
    Numbered(u8),
    Quote,
    Code,
    Heading(u8),
    Rule,
}

impl Block {
    #[inline]
    pub fn is_list(self) -> bool {
        matches!(self, Self::Bullet(_) | Self::Numbered(_))
    }

    #[inline]
    pub fn list_level(self) -> Option<u8> {
        match self {
            Self::Bullet(l) | Self::Numbered(l) => Some(l.min(MAX_LIST_LEVEL)),
            _ => None,
        }
    }

    #[inline]
    pub fn is_heading(self) -> bool {
        matches!(self, Self::Heading(_))
    }

    #[inline]
    pub fn heading_level(self) -> Option<u8> {
        match self {
            Self::Heading(l) => Some(l.clamp(1, MAX_HEADING_LEVEL)),
            _ => None,
        }
    }

    #[inline]
    pub fn is_rule(self) -> bool {
        matches!(self, Self::Rule)
    }

    #[inline]
    pub fn with_level(self, level: u8) -> Self {
        match self {
            Self::Bullet(_) => Self::Bullet(level.min(MAX_LIST_LEVEL)),
            Self::Numbered(_) => Self::Numbered(level.min(MAX_LIST_LEVEL)),
            Self::Heading(_) => Self::Heading(level.clamp(1, MAX_HEADING_LEVEL)),
            other => other,
        }
    }

    #[inline]
    pub fn normalize(self) -> Self {
        match self {
            Self::Bullet(l) => Self::Bullet(l.min(MAX_LIST_LEVEL)),
            Self::Numbered(l) => Self::Numbered(l.min(MAX_LIST_LEVEL)),
            Self::Heading(l) => Self::Heading(l.clamp(1, MAX_HEADING_LEVEL)),
            other => other,
        }
    }

    #[inline]
    pub fn same_kind(self, other: Block) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }

    #[doc(hidden)]
    pub fn kind_bit(self) -> u16 {
        1 << match self {
            Self::Paragraph => 0,
            Self::Bullet(_) => 1,
            Self::Numbered(_) => 2,
            Self::Quote => 3,
            Self::Code => 4,
            Self::Heading(l) => 5 + (l.clamp(1, MAX_HEADING_LEVEL) - 1),
            Self::Rule => 11,
        }
    }

    #[doc(hidden)]
    pub fn heading_size(self, base_size: f32) -> Option<f32> {
        let scale = match self.heading_level()? {
            1 => 1.5,
            2 => 1.3,
            3 => 1.15,
            4 => 1.05,
            5 => 1.0,
            _ => 0.92,
        };
        Some((base_size * scale).round().max(1.0))
    }

    #[doc(hidden)]
    pub fn indent_pt(self, font_size: f32) -> f32 {
        let unit = (font_size * 1.45).round().max(18.0);
        match self {
            Self::Paragraph | Self::Heading(_) | Self::Rule => 0.0,
            Self::Bullet(l) | Self::Numbered(l) => unit * (f32::from(l.min(MAX_LIST_LEVEL)) + 1.0),
            Self::Quote => (font_size * 1.1).round().max(14.0),
            Self::Code => (font_size * 0.75).round().max(10.0),
        }
    }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CodeBlockLayout {
    pub pad_x: Option<f32>,
    pub pad_y: Option<f32>,
    pub margin_y: f32,
    pub line_numbers: bool,
    pub digits_override: u8,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CodeLineGeometry {
    pub text_x: f32,
    pub right_pad: f32,
    pub number_right_x: f32,
    pub divider_x: Option<f32>,
}

#[doc(hidden)]
pub fn code_digits_for_count(line_count: usize) -> u8 {
    let n = line_count.max(1);
    ((n.ilog10() as u8) + 1).max(2)
}

#[doc(hidden)]
pub fn code_run_digits(blocks: &[Block], idx: usize) -> u8 {
    if blocks.get(idx).copied() != Some(Block::Code) {
        return code_digits_for_count(1);
    }
    let mut start = idx;
    while start > 0 && blocks[start - 1] == Block::Code {
        start -= 1;
    }
    let mut end = idx + 1;
    while end < blocks.len() && blocks[end] == Block::Code {
        end += 1;
    }
    code_digits_for_count(end - start)
}

impl CodeBlockLayout {
    pub const DEFAULT: Self = Self {
        pad_x: None,
        pad_y: None,
        margin_y: 0.0,
        line_numbers: false,
        digits_override: 0,
    };

    #[inline]
    pub const fn is_default(self) -> bool {
        self.pad_x.is_none() && self.pad_y.is_none() && self.margin_y == 0.0 && !self.line_numbers
    }

    #[inline]
    pub const fn has_vertical_spacing(self) -> bool {
        let has_pad_y = match self.pad_y {
            Some(p) => p > 0.0,
            None => false,
        };
        has_pad_y || self.margin_y > 0.0
    }

    #[inline]
    pub const fn with_digits(mut self, digits: u8) -> Self {
        self.digits_override = digits;
        self
    }

    pub fn layout_pad_y_px(self, scale: f32) -> f32 {
        match self.pad_y {
            Some(p) if p.is_finite() && p > 0.0 => (p * scale).round(),
            _ => 0.0,
        }
    }

    pub fn margin_y_px(self, scale: f32) -> f32 {
        if self.margin_y.is_finite() && self.margin_y > 0.0 {
            (self.margin_y * scale).round()
        } else {
            0.0
        }
    }

    pub fn paint_pad_y_px(self, scale: f32, tk: f32) -> f32 {
        let pt = match self.pad_y {
            Some(p) if p.is_finite() && p >= 0.0 => p,
            Some(_) => 0.0,
            None => 2.0,
        };
        if tk == 1.0 { (pt * scale).round() } else { pt * scale * tk }
    }

    pub fn line_geometry(self, font_size: f32, scale: f32, digits: u8) -> CodeLineGeometry {
        let default_pad = Block::Code.indent_pt(font_size);
        let pad_x_pt = match self.pad_x {
            Some(p) if p.is_finite() && p >= 0.0 => p,
            Some(_) => 0.0,
            None => default_pad,
        };
        let pad_x_px = (pad_x_pt * scale).round();
        if !self.line_numbers {
            return CodeLineGeometry {
                text_x: pad_x_px,
                right_pad: pad_x_px,
                number_right_x: 0.0,
                divider_x: None,
            };
        }
        let d = f32::from(digits.max(2));
        let num_w_pt = (d * font_size * 0.65).ceil();
        let gap_l_pt = (font_size * 0.5).round().max(6.0);
        let div_w_pt = 1.0;
        let gap_r_pt = (font_size * 0.65).round().max(8.0);
        let number_right_x = ((pad_x_pt + num_w_pt) * scale).round();
        let divider_x = ((pad_x_pt + num_w_pt + gap_l_pt) * scale).round();
        let text_x = ((pad_x_pt + num_w_pt + gap_l_pt + div_w_pt + gap_r_pt) * scale).round();
        CodeLineGeometry { text_x, right_pad: pad_x_px, number_right_x, divider_x: Some(divider_x) }
    }
}
