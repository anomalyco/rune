//! Interned element names ([`TapeName`]) and explicit recording-sync state machine ([`RecState`]).

use std::mem::size_of;

use zeroize::Zeroize;

/// Interned element name on a [`Tape`] or [`Clip`](super::Clip).
///
/// Static `El::trace_name` labels and empty/redacted slots borrow `&'static str` with zero heap
/// allocation; dynamic keys and paths freeze into an exact-fit `Box<str>` with zero `String`
/// capacity-doubling slack.
#[derive(Clone, Debug, Eq)]
pub(crate) enum TapeName {
    Static(&'static str),
    Dyn(Box<str>),
}

const _: () = assert!(size_of::<TapeName>() <= size_of::<String>());

impl TapeName {
    pub(crate) const EMPTY: Self = Self::Static("");

    #[inline]
    pub(crate) fn from_str(s: &str) -> Self {
        if s.is_empty() {
            Self::EMPTY
        } else {
            Self::Dyn(Box::from(s))
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn from_dyn(mut s: String) -> Self {
        if s.is_empty() {
            if s.capacity() > 0 {
                s.zeroize();
            }
            Self::EMPTY
        } else if s.capacity() != s.len() {
            let boxed: Box<str> = Box::from(s.as_str());
            s.zeroize();
            Self::Dyn(boxed)
        } else {
            Self::Dyn(s.into_boxed_str())
        }
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Static(s) => s,
            Self::Dyn(b) => b,
        }
    }

    /// Exact Rust-heap bytes owned by this name (`0` for static/empty, `len` for dynamic `Box<str>`).
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Static(_) => 0,
            Self::Dyn(b) => b.len(),
        }
    }

    /// Volatile-zeroizes any dynamic heap buffer and resets this slot to [`Self::EMPTY`].
    #[inline]
    pub(super) fn zeroize_and_clear(&mut self) {
        if let Self::Dyn(boxed) = std::mem::replace(self, Self::EMPTY) {
            let mut s = String::from(boxed);
            s.zeroize();
        }
    }
}

impl std::ops::Deref for TapeName {
    type Target = str;
    #[inline(always)]
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl AsRef<str> for TapeName {
    #[inline(always)]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}
impl PartialEq for TapeName {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}
impl PartialEq<str> for TapeName {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}
impl PartialEq<&str> for TapeName {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecState {
    NeedsSync,
    Synced {
        writer_id: u64,
        viewport_bits: (u32, u32),
    },
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecEvent {
    Freeze,
    Resume,
    MarkNeedsSync,
    EndFullFrame {
        writer_id: u64,
        viewport_bits: (u32, u32),
    },
}

impl RecState {
    #[inline]
    pub(crate) fn step(&mut self, event: RecEvent) {
        *self = match (*self, event) {
            (_, RecEvent::Freeze) => RecState::Paused,
            (RecState::Paused, RecEvent::Resume) => RecState::NeedsSync,
            (state, RecEvent::Resume) => state,
            (RecState::Paused, RecEvent::MarkNeedsSync) => RecState::Paused,
            (_, RecEvent::MarkNeedsSync) => RecState::NeedsSync,
            (RecState::Paused, RecEvent::EndFullFrame { .. }) => RecState::Paused,
            (
                _,
                RecEvent::EndFullFrame {
                    writer_id,
                    viewport_bits,
                },
            ) => RecState::Synced {
                writer_id,
                viewport_bits,
            },
        };
    }

    #[inline]
    pub(crate) fn is_paused(self) -> bool {
        matches!(self, RecState::Paused)
    }
}
