//! Paragraph-level block attributes for `\n`-delimited lines.

/// Maximum nesting level (`0..=MAX_LIST_LEVEL`) for [`Block::Bullet`] and [`Block::Numbered`].
pub const MAX_LIST_LEVEL: u8 = 3;

/// Maximum heading level (`1..=MAX_HEADING_LEVEL`) for [`Block::Heading`].
pub const MAX_HEADING_LEVEL: u8 = 6;

/// Paragraph-level block attribute for a `\n`-delimited line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Block {
    #[default]
    Paragraph,
    /// Bullet list item (`•`, `◦`, `▪`) at nesting level `0..=MAX_LIST_LEVEL`.
    Bullet(u8),
    /// Numbered list item (`1.`, `2.`, …) at nesting level `0..=MAX_LIST_LEVEL`.
    Numbered(u8),
    /// Indented quote paragraph with a vertical left bar.
    Quote,
    /// Monospace code block line with a background fill; inline marks do not apply.
    Code,
    /// Heading paragraph at level `1..=MAX_HEADING_LEVEL` (HTML `<h1>`–`<h6>`).
    Heading(u8),
    /// Non-editable horizontal rule divider line (HTML `<hr>`).
    Rule,
}

impl Block {
    pub fn is_list(self) -> bool {
        matches!(self, Block::Bullet(_) | Block::Numbered(_))
    }

    pub fn list_level(self) -> Option<u8> {
        match self {
            Block::Bullet(l) | Block::Numbered(l) => Some(l),
            _ => None,
        }
    }

    pub fn is_heading(self) -> bool {
        matches!(self, Block::Heading(_))
    }

    /// Heading level (`1..=MAX_HEADING_LEVEL`) when `self` is [`Block::Heading`].
    pub fn heading_level(self) -> Option<u8> {
        match self {
            Block::Heading(l) => Some(l.clamp(1, MAX_HEADING_LEVEL)),
            _ => None,
        }
    }

    pub fn is_rule(self) -> bool {
        matches!(self, Block::Rule)
    }

    pub fn with_level(self, level: u8) -> Self {
        let l = level.min(MAX_LIST_LEVEL);
        match self {
            Block::Bullet(_) => Block::Bullet(l),
            Block::Numbered(_) => Block::Numbered(l),
            other => other,
        }
    }

    /// Clamp list nesting levels (`0..=MAX_LIST_LEVEL`) and heading levels (`1..=MAX_HEADING_LEVEL`).
    pub fn normalize(self) -> Self {
        match self {
            Block::Bullet(l) => Block::Bullet(l.min(MAX_LIST_LEVEL)),
            Block::Numbered(l) => Block::Numbered(l.min(MAX_LIST_LEVEL)),
            Block::Heading(l) => Block::Heading(l.clamp(1, MAX_HEADING_LEVEL)),
            other => other,
        }
    }

    /// Whether `self` and `other` share the same block kind (ignoring list nesting level, while
    /// distinct heading levels differ so toggling H2 on an H1 switches levels instead of clearing).
    pub fn same_kind(self, other: Block) -> bool {
        match (self, other) {
            (Block::Paragraph, Block::Paragraph)
            | (Block::Bullet(_), Block::Bullet(_))
            | (Block::Numbered(_), Block::Numbered(_))
            | (Block::Quote, Block::Quote)
            | (Block::Code, Block::Code)
            | (Block::Rule, Block::Rule) => true,
            (Block::Heading(a), Block::Heading(b)) => {
                a.clamp(1, MAX_HEADING_LEVEL) == b.clamp(1, MAX_HEADING_LEVEL)
            }
            _ => false,
        }
    }

    /// This block's kind as one bit, for `TextEdit::allow_blocks`.
    #[doc(hidden)]
    pub fn kind_bit(self) -> u16 {
        1 << match self {
            Block::Paragraph => 0,
            Block::Bullet(_) => 1,
            Block::Numbered(_) => 2,
            Block::Quote => 3,
            Block::Code => 4,
            Block::Heading(l) => 5 + (l.clamp(1, MAX_HEADING_LEVEL) - 1),
            Block::Rule => 11,
        }
    }

    /// Default heading font size in points derived from a field's body `base_size`.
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

    /// Left indentation in points (before scale) for this block type.
    #[doc(hidden)]
    pub fn indent_pt(self, font_size: f32) -> f32 {
        let unit = (font_size * 1.45).round().max(18.0);
        match self {
            Block::Paragraph | Block::Heading(_) | Block::Rule => 0.0,
            Block::Bullet(l) | Block::Numbered(l) => unit * (l.min(MAX_LIST_LEVEL) as f32 + 1.0),
            Block::Quote => (font_size * 1.1).round().max(14.0),
            Block::Code => (font_size * 0.75).round().max(10.0),
        }
    }

    /// Left indent and right padding in device px reserved during line breaking for this block.
    pub(crate) fn pad_px(self, font_size: f32, scale: f32) -> [f32; 2] {
        let indent = (self.indent_pt(font_size) * scale).round();
        let right = if self == Block::Code { indent } else { 0.0 };
        [indent, right]
    }
}
