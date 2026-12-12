//! Interned element names ([`TapeName`]) and explicit recording-sync state machine ([`RecState`]).

use std::collections::VecDeque;
use std::mem::size_of;

use zeroize::Zeroize;

/// Domain-separator high bit: clear (`0`) for path-hashed stable keys and set (`1`) for
/// empty-path `NodeId` fallback keys so a raw `NodeId` can never collide with a path hash.
const NODE_ID_KEY_BIT: u64 = 1u64 << 63;

/// Deterministic 64-bit FNV-1a + SplitMix64 finalizer over `bytes`.
#[inline]
fn hash_path_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// Deterministic 64-bit stable element key for [`Tape`](super::Tape): hashes `path` when
/// non-empty (bit 63 = `0`) so remounted/unparked subtrees that receive a fresh transient
/// `NodeId` reuse their existing tape slot and interned name; falls back to `node_id` tagged
/// with `1 << 63` (bit 63 = `1`) only when `path` is empty.
#[inline]
pub(crate) fn stable_element_key(path: &str, node_id: u64) -> u64 {
    if path.is_empty() {
        NODE_ID_KEY_BIT | node_id
    } else {
        hash_path_64(path.as_bytes()) & !NODE_ID_KEY_BIT
    }
}

#[inline]
pub(super) fn viewport_bits(viewport: (f32, f32)) -> (u32, u32) {
    (viewport.0.to_bits(), viewport.1.to_bits())
}

pub(super) fn retain_by_mask<T>(vec: &mut Vec<T>, keep: &[bool]) {
    let mut i = 0usize;
    vec.retain(|_| {
        let kept = keep[i];
        i += 1;
        kept
    });
}

pub(super) fn shrink_vec_slack<T>(vec: &mut Vec<T>, floor: usize) {
    let len = vec.len();
    let trigger = len.saturating_add(len / 2).max(floor);
    if vec.capacity() > trigger {
        let target = len.saturating_add(len / 4).max(floor);
        vec.shrink_to(target);
    }
}

pub(super) fn shrink_deque_slack<T>(deque: &mut VecDeque<T>, floor: usize) {
    let len = deque.len();
    let trigger = len.saturating_add(len / 2).max(floor);
    if deque.capacity() > trigger {
        let target = len.saturating_add(len / 4).max(floor);
        deque.shrink_to(target);
    }
}

#[inline]
pub(super) fn vec_bytes<T>(vec: &Vec<T>) -> usize {
    vec.capacity().saturating_mul(size_of::<T>())
}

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
