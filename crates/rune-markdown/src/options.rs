//! Feature flags controlling optional Markdown extensions.

use core::ops::{
    BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Not, Sub, SubAssign,
};

/// Bitflag set enabling optional Markdown syntax extensions.
///
/// Bit positions match `pulldown-cmark` 0.13 for every shared flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Options(u32);

impl Options {
    /// Enables GFM pipe tables.
    pub const ENABLE_TABLES: Self = Self(1 << 1);
    /// Enables footnote definitions (`[^label]: ...`) and references (`[^label]`).
    pub const ENABLE_FOOTNOTES: Self = Self(1 << 2);
    /// Enables GFM strikethrough (`~text~` and `~~text~~`).
    pub const ENABLE_STRIKETHROUGH: Self = Self(1 << 3);
    /// Enables GFM task list item markers (`- [ ]` / `- [x]`).
    pub const ENABLE_TASKLISTS: Self = Self(1 << 4);
    /// Enables typographic ellipsis and en/em dash replacements (`...`, `--`, `---`).
    pub const ENABLE_SMART_PUNCTUATION: Self = Self(1 << 5);
    /// Enables trailing ATX heading attributes (`{#id .class}`).
    pub const ENABLE_HEADING_ATTRIBUTES: Self = Self(1 << 6);
    /// Enables inline (`$...$`) and display (`$$...$$`) math events.
    pub const ENABLE_MATH: Self = Self(1 << 10);
    /// Enables GFM blockquote callouts (`[!NOTE]`, etc.) and bare-URL autolinks.
    pub const ENABLE_GFM: Self = Self(1 << 11);
    /// Enables GFM bare-URL autolinks (`http://`, `https://`, `www.`) independently.
    pub const ENABLE_AUTOLINKS: Self = Self(1 << 12);
    /// Omits synthetic empty [`crate::Tag::TableCell`] events for absent trailing columns in short
    /// GFM table rows. Intentionally excluded from [`Self::all`] so extension-only callers preserve
    /// GFM/HTML-parity cell padding.
    pub const NO_TABLE_CELL_PADDING: Self = Self(1 << 13);
    /// Allows a GFM pipe table (when [`Self::ENABLE_TABLES`] is also set) to interrupt a
    /// multi-line paragraph without a preceding blank line when the immediately preceding line
    /// contains an unescaped `|` and matches the delimiter row's column count. Intentionally
    /// excluded from [`Self::all`] so extension-only callers preserve `pulldown-cmark` 0.13 parity.
    pub const TABLES_INTERRUPT_PARAGRAPH: Self = Self(1 << 14);
    /// Restricts GFM strikethrough (when [`Self::ENABLE_STRIKETHROUGH`] is also set) to
    /// double-tilde runs (`~~text~~`), keeping single tildes (`~`) literal. Intentionally excluded
    /// from [`Self::all`] so extension-only callers preserve `pulldown-cmark` 0.13 parity.
    pub const STRIKETHROUGH_DOUBLE_TILDE: Self = Self(1 << 15);
    /// Enables GFM blockquote alerts (`[!NOTE]`, `[!TIP]`, `[!IMPORTANT]`, `[!WARNING]`,
    /// `[!CAUTION]`) independently of bare-URL autolinks.
    pub const ENABLE_ALERTS: Self = Self(1 << 16);

    const ALL_BITS: u32 = Self::ENABLE_TABLES.0
        | Self::ENABLE_FOOTNOTES.0
        | Self::ENABLE_STRIKETHROUGH.0
        | Self::ENABLE_TASKLISTS.0
        | Self::ENABLE_SMART_PUNCTUATION.0
        | Self::ENABLE_HEADING_ATTRIBUTES.0
        | Self::ENABLE_MATH.0
        | Self::ENABLE_GFM.0
        | Self::ENABLE_AUTOLINKS.0
        | Self::ENABLE_ALERTS.0;

    /// All recognized option bits, including opt-in behavior flags excluded from [`Self::all`].
    const KNOWN_BITS: u32 = Self::ALL_BITS
        | Self::NO_TABLE_CELL_PADDING.0
        | Self::TABLES_INTERRUPT_PARAGRAPH.0
        | Self::STRIKETHROUGH_DOUBLE_TILDE.0;

    /// Returns an empty set of options (strict CommonMark).
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Returns a set containing every supported syntax extension (excluding opt-in modifiers such
    /// as [`Self::NO_TABLE_CELL_PADDING`], [`Self::TABLES_INTERRUPT_PARAGRAPH`], and
    /// [`Self::STRIKETHROUGH_DOUBLE_TILDE`]).
    #[must_use]
    pub const fn all() -> Self {
        Self(Self::ALL_BITS)
    }

    /// Returns the underlying raw bitmask.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Constructs an [`Options`] value from raw bits, clearing unknown flags.
    #[must_use]
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::KNOWN_BITS)
    }

    /// Returns `true` if no options are set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if all flags in `other` are set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any flag in `other` is set in `self`.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Inserts all flags from `other` into `self`.
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Removes all flags in `other` from `self`.
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Sets or clears all flags in `other` according to `value`.
    pub fn set(&mut self, other: Self, value: bool) {
        if value {
            self.insert(other);
        } else {
            self.remove(other);
        }
    }

    /// Returns the union of `self` and `other`.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns the intersection of `self` and `other`.
    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Returns the flags in `self` that are not in `other`.
    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Returns `true` when bare-URL GFM autolinking is active.
    #[inline]
    pub(crate) const fn bare_autolinks(self) -> bool {
        self.contains(Self::ENABLE_AUTOLINKS) || self.contains(Self::ENABLE_GFM)
    }
}

impl BitOr for Options {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for Options {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for Options {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for Options {
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl BitXor for Options {
    type Output = Self;

    fn bitxor(self, rhs: Self) -> Self {
        Self(self.0 ^ rhs.0)
    }
}

impl BitXorAssign for Options {
    fn bitxor_assign(&mut self, rhs: Self) {
        self.0 ^= rhs.0;
    }
}

impl Sub for Options {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self(self.0 & !rhs.0)
    }
}

impl SubAssign for Options {
    fn sub_assign(&mut self, rhs: Self) {
        self.0 &= !rhs.0;
    }
}

impl Not for Options {
    type Output = Self;

    fn not(self) -> Self {
        Self(!self.0 & Self::KNOWN_BITS)
    }
}

#[cfg(test)]
mod tests {
    use super::Options;

    #[test]
    fn no_table_cell_padding_round_trips_without_changing_all() {
        assert!(!Options::all().contains(Options::NO_TABLE_CELL_PADDING));
        assert_eq!(
            Options::from_bits_truncate(Options::NO_TABLE_CELL_PADDING.bits()),
            Options::NO_TABLE_CELL_PADDING,
        );
        let combined = Options::ENABLE_TABLES | Options::NO_TABLE_CELL_PADDING;
        assert_eq!(Options::from_bits_truncate(combined.bits() | (1 << 31)), combined);
        assert_eq!(combined & !Options::ENABLE_MATH, combined);
        assert!(!Options::all().contains(Options::TABLES_INTERRUPT_PARAGRAPH));
        assert_ne!(
            Options::NO_TABLE_CELL_PADDING,
            Options::TABLES_INTERRUPT_PARAGRAPH
        );
        assert_eq!(
            Options::from_bits_truncate(Options::TABLES_INTERRUPT_PARAGRAPH.bits()),
            Options::TABLES_INTERRUPT_PARAGRAPH,
        );
        let both = combined | Options::TABLES_INTERRUPT_PARAGRAPH;
        assert_eq!(Options::from_bits_truncate(both.bits() | (1 << 31)), both);
        assert!(!Options::all().contains(Options::STRIKETHROUGH_DOUBLE_TILDE));
        assert_ne!(
            Options::TABLES_INTERRUPT_PARAGRAPH,
            Options::STRIKETHROUGH_DOUBLE_TILDE
        );
        assert_ne!(
            Options::NO_TABLE_CELL_PADDING,
            Options::STRIKETHROUGH_DOUBLE_TILDE
        );
        assert_eq!(
            Options::from_bits_truncate(Options::STRIKETHROUGH_DOUBLE_TILDE.bits()),
            Options::STRIKETHROUGH_DOUBLE_TILDE,
        );
        let all_mods = both | Options::STRIKETHROUGH_DOUBLE_TILDE;
        assert_eq!(Options::from_bits_truncate(all_mods.bits() | (1 << 31)), all_mods);
        assert_eq!(all_mods & !Options::ENABLE_MATH, all_mods);
    }
}
