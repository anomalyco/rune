use super::Elide;

/// Packed internal booleans and tiny enums on [`TextSpec`](super::TextSpec).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct TextFlags(u16);

impl TextFlags {
    /// See [`El::wrap_greedy`](crate::El::wrap_greedy).
    #[doc(hidden)] pub const GREEDY: u16 = 1 << 0;
    /// [`El::selectable`](crate::El::selectable) gave the element its `Cursor::Text`, which an
    /// [`El::selection_enabled`](crate::El::selection_enabled)`(false)` subtree takes back.
    #[doc(hidden)] pub const SELECTABLE_CURSOR: u16 = 1 << 1;
    /// [`El::link_menu`](crate::El::link_menu)`(false)`: suppress Rune's default Open Link / Copy Link
    /// context menu on inline [`Link`](crate::text::Link) spans.
    #[doc(hidden)] pub const NO_LINK_MENU: u16 = 1 << 2;
    /// [`El::caret_blink`](crate::El::caret_blink)`(false)`: keep the caret steady instead of blinking.
    #[doc(hidden)] pub const NO_CARET_BLINK: u16 = 1 << 3;
    /// See [`El::justify_total_fit`](crate::El::justify_total_fit).
    #[doc(hidden)] pub const TOTAL_FIT: u16 = 1 << 4;
    /// Whether `TextSpec::shape_scale` and `TextSpec::shape_key` hold a valid shape key.
    #[doc(hidden)] pub const SHAPE_KEYED: u16 = 1 << 5;
    /// `color` came from [`El::color`](crate::El::color); without it the text takes the
    /// window's foreground ([`Cx::foreground`](crate::Cx::foreground)) when the view sets one.
    #[doc(hidden)] pub const INKED: u16 = 1 << 6;
    /// See [`El::wrap_anywhere`](crate::El::wrap_anywhere).
    #[doc(hidden)] pub const WRAP_ANYWHERE: u16 = 1 << 7;
    /// Drawn text lives directly in the sibling [`InputSpec::edit`](crate::el::InputSpec::edit)'s
    /// `text` field rather than a duplicate `TextSpec::content` `String` (plain, non-secure,
    /// un-transformed, non-composing `text_input` only).
    #[doc(hidden)] pub const INPUT_PLAIN_CONTENT: u16 = 1 << 15;

    const ELIDE_SHIFT: u32 = 8;
    const ELIDE_MASK: u16 = 0b11 << Self::ELIDE_SHIFT;
    const CASE_SHIFT: u32 = 10;
    const CASE_MASK: u16 = 0b11 << Self::CASE_SHIFT;
    /// Unused `CASE_MASK` sentinel (`case() == None`) marking that memo sealing eagerly folded
    /// pending `TextCold::isolates` into `content` and `uncopied`.
    const CASE_SEALED_ISOLATES: u16 = 3 << Self::CASE_SHIFT;
    const DIR_SHIFT: u32 = 12;
    const DIR_MASK: u16 = 0b111 << Self::DIR_SHIFT;

    #[inline(always)]
    #[doc(hidden)] pub const fn has(self, bit: u16) -> bool { self.0 & bit != 0 }

    #[inline(always)]
    #[doc(hidden)] pub fn set(&mut self, bit: u16, on: bool) {
        if on { self.0 |= bit; } else { self.0 &= !bit; }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn elide(self) -> Elide {
        match (self.0 & Self::ELIDE_MASK) >> Self::ELIDE_SHIFT {
            1 => Elide::Middle,
            2 => Elide::Head,
            _ => Elide::End,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_elide(&mut self, elide: Elide) {
        let bits = match elide {
            Elide::End => 0,
            Elide::Middle => 1,
            Elide::Head => 2,
        };
        self.0 = (self.0 & !Self::ELIDE_MASK) | (bits << Self::ELIDE_SHIFT);
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn case(self) -> Option<crate::TextCase> {
        match (self.0 & Self::CASE_MASK) >> Self::CASE_SHIFT {
            1 => Some(crate::TextCase::Uppercase),
            2 => Some(crate::TextCase::Lowercase),
            _ => None,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_case(&mut self, case: Option<crate::TextCase>) {
        debug_assert!(case.is_none() || !self.has_sealed_isolates(), "unseal isolates before setting TextCase");
        let bits = match case {
            None if self.has_sealed_isolates() => 3,
            None => 0,
            Some(crate::TextCase::Uppercase) => 1,
            Some(crate::TextCase::Lowercase) => 2,
        };
        self.0 = (self.0 & !Self::CASE_MASK) | (bits << Self::CASE_SHIFT);
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn has_sealed_isolates(self) -> bool {
        (self.0 & Self::CASE_MASK) == Self::CASE_SEALED_ISOLATES
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_sealed_isolates(&mut self, on: bool) {
        debug_assert!(!on || self.case().is_none());
        if on {
            self.0 = (self.0 & !Self::CASE_MASK) | Self::CASE_SEALED_ISOLATES;
        } else if self.has_sealed_isolates() {
            self.0 &= !Self::CASE_MASK;
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn without_sealed_isolates(self) -> Self {
        if self.has_sealed_isolates() {
            Self(self.0 & !Self::CASE_MASK)
        } else {
            self
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn dir(self) -> TextDir {
        use crate::el::Flow;
        match (self.0 & Self::DIR_MASK) >> Self::DIR_SHIFT {
            1 => TextDir::ByteOrder,
            2 => TextDir::Fixed(Flow::Ltr),
            3 => TextDir::Fixed(Flow::Rtl),
            4 => TextDir::Plaintext(None),
            5 => TextDir::Plaintext(Some(Flow::Ltr)),
            6 => TextDir::Plaintext(Some(Flow::Rtl)),
            _ => TextDir::Auto,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_dir(&mut self, dir: TextDir) {
        use crate::el::Flow;
        let bits = match dir {
            TextDir::Auto => 0,
            TextDir::ByteOrder => 1,
            TextDir::Fixed(Flow::Ltr) => 2,
            TextDir::Fixed(Flow::Rtl) => 3,
            TextDir::Plaintext(None) => 4,
            TextDir::Plaintext(Some(Flow::Ltr)) => 5,
            TextDir::Plaintext(Some(Flow::Rtl)) => 6,
        };
        self.0 = (self.0 & !Self::DIR_MASK) | (bits << Self::DIR_SHIFT);
    }
}

#[doc(hidden)] pub use rune_text_types::TextDir;

/// What moves a text's [`TextDir`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum TextDirEvent {
    /// `El::dir_by_paragraph`.
    ByParagraph,
    /// Flattening resolved the element's direction: `None` when nothing above it sets one.
    Flatten(Option<crate::el::Flow>),
}

/// One step of a text's [`TextDir`]: by-paragraph text keeps its own directions whatever
/// direction the element resolves to.
#[inline]
#[doc(hidden)] pub fn step_text_dir(state: TextDir, event: TextDirEvent) -> TextDir {
    match (state, event) {
        (TextDir::ByteOrder, _) => TextDir::ByteOrder,
        (TextDir::Plaintext(flow), TextDirEvent::ByParagraph) => TextDir::Plaintext(flow),
        (_, TextDirEvent::ByParagraph) => TextDir::Plaintext(None),
        (TextDir::Plaintext(_), TextDirEvent::Flatten(flow)) => TextDir::Plaintext(flow),
        (_, TextDirEvent::Flatten(Some(flow))) => TextDir::Fixed(flow),
        (_, TextDirEvent::Flatten(None)) => TextDir::Auto,
    }
}
