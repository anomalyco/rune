//! Text direction primitives and lightweight whitespace collapsing without `rune-unicode`.

use std::borrow::Cow;

use super::engine::{BaseDirection, BrokenParagraph};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
    Auto,
}

impl Direction {
    pub fn of(text: &str) -> Option<Direction> {
        first_strong_char(text, true)
    }

    #[inline]
    pub fn is_rtl(self) -> bool {
        matches!(self, Self::Rtl)
    }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Flow {
    #[default]
    Ltr,
    Rtl,
}

impl Flow {
    #[inline]
    pub fn of_layout(layout: &BrokenParagraph) -> Flow {
        if layout.is_rtl() { Self::Rtl } else { Self::Ltr }
    }

    #[inline]
    pub fn base(self) -> BaseDirection {
        match self {
            Self::Ltr => BaseDirection::Ltr,
            Self::Rtl => BaseDirection::Rtl,
        }
    }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextDir {
    #[default]
    Auto,
    Fixed(Flow),
    Plaintext(Option<Flow>),
    ByteOrder,
}

#[inline]
fn is_rtl_scalar(c: char) -> bool {
    matches!(
        c as u32,
        0x0590..=0x05FF
            | 0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x08A0..=0x08FF
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFF
    )
}

#[doc(hidden)]
pub fn first_strong_char(text: &str, across: bool) -> Option<Direction> {
    for c in text.chars() {
        if !across && (c == '\n' || c == '\r' || c == '\u{2029}') {
            return None;
        }
        if is_rtl_scalar(c) {
            return Some(Direction::Rtl);
        }
        if c.is_alphabetic() {
            return Some(Direction::Ltr);
        }
    }
    None
}

#[doc(hidden)]
pub fn paragraph_ranges(content: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let bytes = content.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            out.push((start, i));
            start = i + 1;
        }
        i += 1;
    }
    out.push((start, bytes.len()));
    out
}

pub fn collapse_whitespace(s: &str) -> Cow<'_, str> {
    let trimmed = s.trim();
    let mut needs_alloc = trimmed.len() != s.len();
    if !needs_alloc {
        let mut prev_ws = false;
        for c in trimmed.chars() {
            if c.is_whitespace() {
                if c != ' ' || prev_ws {
                    needs_alloc = true;
                    break;
                }
                prev_ws = true;
            } else {
                prev_ws = false;
            }
        }
    }
    if !needs_alloc {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_ws = false;
    for c in trimmed.chars() {
        if c.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(c);
            prev_ws = false;
        }
    }
    Cow::Owned(out)
}

pub fn collapse_whitespace_owned(s: String) -> String {
    match collapse_whitespace(&s) {
        Cow::Borrowed(_) => s,
        Cow::Owned(owned) => owned,
    }
}
