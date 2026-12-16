#![forbid(unsafe_code)]

//! Foundation text primitives shared across layout and editing crates without pulling in a
//! shaping engine.

/// Determines how a caret attaches to a cluster at a soft-wrap or bidi boundary.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Affinity {
    /// Caret is attached to the character that is logically following in the text stream
    /// (for example, the start of the next visual line after a soft wrap).
    #[default]
    Downstream = 0,
    /// Caret is attached to the character that is logically preceding in the text stream
    /// (for example, the end of the preceding visual line before a soft wrap).
    Upstream = 1,
}

impl Affinity {
    /// Returns the opposite caret affinity (`Downstream` ↔ `Upstream`).
    #[must_use]
    #[inline]
    pub const fn invert(self) -> Self {
        match self {
            Self::Downstream => Self::Upstream,
            Self::Upstream => Self::Downstream,
        }
    }
}

/// Encodes `s` as a NUL-terminated UTF-16 buffer with a single allocation (no reallocations,
/// since a UTF-8 string's UTF-16 unit count never exceeds its byte length).
#[inline]
pub fn encode_wide_nul(s: &str) -> Vec<u16> {
    let mut wide = Vec::with_capacity(s.len().saturating_add(1));
    wide.extend(s.encode_utf16());
    wide.push(0);
    wide
}

/// Clears `buf`, encodes every slice in `parts` sequentially as UTF-16, and appends a trailing
/// NUL terminator without releasing `buf`'s allocation.
#[inline]
pub fn encode_wide_nul_into(buf: &mut Vec<u16>, parts: &[&str]) {
    buf.clear();
    let bound = parts
        .iter()
        .fold(1usize, |acc, s| acc.saturating_add(s.len()));
    buf.reserve(bound);
    for part in parts {
        buf.extend(part.encode_utf16());
    }
    buf.push(0);
}

#[cfg(test)]
#[path = "text_tests.rs"]
mod tests;
