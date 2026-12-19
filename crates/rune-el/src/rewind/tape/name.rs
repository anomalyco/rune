//! Interned element names ([`TapeName`]) and explicit recording-sync state machine ([`RecState`]).

use std::collections::VecDeque;
use std::mem::size_of;

use rune_core::wipe::wipe;

/// High-two-bit domain tags on [`StableKey::primary`]:
/// - `00`: path-hashed stable element key (62-bit primary + 64-bit independent secondary = 126 bits)
/// - `10`: empty-path `NodeId` fallback or raw test `NodeId` key (`secondary` holds full `node_id`)
/// - `11`: synthetic `.runecap`-only capture ID (disjoint from every `Tape` element key)
const KEY_TAG_MASK: u64 = 0b11u64 << 62;
const NODE_ID_KEY_TAG: u64 = 0b10u64 << 62;
const SYNTHETIC_KEY_TAG: u64 = 0b11u64 << 62;
/// Disjoint bit within `SYNTHETIC_KEY_TAG` for reclaimed free-list tombstones (below bit 61
/// reserved for capture-ingestion fallback IDs).
const FREE_SLOT_KEY_BIT: u64 = 1u64 << 60;

/// SplitMix64 finalizer for full 64-bit avalanche across similar prefixes/suffixes.
#[inline]
fn splitmix64(mut h: u64) -> u64 {
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

/// Computes an independent, length-salted 126-bit deterministic digest `(primary, secondary)` over
/// `bytes` in a single 8-byte-wide pass with two independent SplitMix64-finalized lanes so distinct
/// paths colliding on one lane still produce distinct [`StableKey`] values without storing raw
/// path text (preserving `privacy_safe` and `secure` redaction).
#[inline]
fn hash_path_pair(bytes: &[u8]) -> (u64, u64) {
    let len = bytes.len() as u64;
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325 ^ len.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut h2: u64 = 0x243f_6a88_85a3_08d3 ^ len.wrapping_mul(0x517c_c1b7_2722_0a95);
    let (chunks, tail) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        let w = u64::from_le_bytes(chunk);
        h1 = (h1.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        h2 = (h2.rotate_left(13) ^ w.swap_bytes()).wrapping_mul(0xff51_afd7_ed55_8ccd);
    }
    if !tail.is_empty() {
        let mut buf = [0u8; 8];
        buf[..tail.len()].copy_from_slice(tail);
        let w = u64::from_le_bytes(buf);
        h1 = (h1.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        h2 = (h2.rotate_left(13) ^ w.swap_bytes()).wrapping_mul(0xff51_afd7_ed55_8ccd);
    }
    (splitmix64(h1) & !KEY_TAG_MASK, splitmix64(h2 ^ len))
}

/// Collision-resistant 128-bit stable element identity shared by [`Tape`](super::Tape) and
/// [`CaptureIdTable`](crate::rewind::capture::CaptureIdTable).
///
/// Non-empty paths hash into `(primary, secondary)` (126 independent bits) with zero raw path
/// retention; empty paths fall back to `node_id` tagged with `NODE_ID_KEY_TAG` while preserving
/// the full 64-bit `node_id` in `secondary`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[doc(hidden)] pub struct StableKey {
    pub primary: u64,
    #[doc(hidden)] pub secondary: u64,
}

impl StableKey {
    #[inline]
    #[doc(hidden)] pub fn for_path(path: &str, node_id: u64) -> Self {
        if path.is_empty() {
            Self::from_raw_node(node_id)
        } else {
            let (primary, secondary) = hash_path_pair(path.as_bytes());
            Self { primary, secondary }
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn from_raw_node(node_id: u64) -> Self {
        Self {
            primary: NODE_ID_KEY_TAG | (node_id & !KEY_TAG_MASK),
            secondary: node_id,
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn synthetic(id: u64) -> Self {
        Self {
            primary: SYNTHETIC_KEY_TAG | (id & !KEY_TAG_MASK),
            secondary: id,
        }
    }

    /// Unique tombstone written into reclaimed free-list slots so cached-slot lookups never match
    /// a recycled or unoccupied slot and capture ingestion assigns distinct IDs.
    #[inline]
    #[doc(hidden)] pub const fn free_slot(id: u32) -> Self {
        Self::synthetic(FREE_SLOT_KEY_BIT | (id as u64))
    }

    /// Immutable 64-bit identifier exposed via `Clip::node_id` (`node_id` for empty-path/test
    /// keys and `secondary` for path-hashed keys).
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub const fn legacy_id(self) -> u64 {
        self.secondary
    }
}

#[inline]
#[doc(hidden)] pub fn viewport_bits(viewport: (f32, f32)) -> (u32, u32) {
    (viewport.0.to_bits(), viewport.1.to_bits())
}

#[doc(hidden)] pub fn retain_by_mask<T>(vec: &mut Vec<T>, keep: &[bool]) {
    let mut i = 0usize;
    vec.retain(|_| {
        let kept = keep[i];
        i += 1;
        kept
    });
}

#[doc(hidden)] pub fn shrink_vec_slack<T>(vec: &mut Vec<T>, floor: usize) {
    let len = vec.len();
    let trigger = len.saturating_add(len / 2).max(floor);
    if vec.capacity() > trigger {
        let target = len.saturating_add(len / 4).max(floor);
        vec.shrink_to(target);
    }
}

#[doc(hidden)] pub fn shrink_deque_slack<T>(deque: &mut VecDeque<T>, floor: usize) {
    let len = deque.len();
    let trigger = len.saturating_add(len / 2).max(floor);
    if deque.capacity() > trigger {
        let target = len.saturating_add(len / 4).max(floor);
        deque.shrink_to(target);
    }
}

/// Budget-pressure `Vec` shrink with `2x` hysteresis: only shrinks when capacity strictly
/// exceeds `2 * max(len, floor)`, leaving `1.25x` growth headroom and never collapsing active
/// scratch buffers to zero.
#[doc(hidden)] pub fn shrink_vec_hysteresis<T>(vec: &mut Vec<T>, floor: usize) {
    let base = vec.len().max(floor);
    if vec.capacity() > base.saturating_mul(2) {
        vec.shrink_to(base.saturating_add(base / 4).max(floor));
    }
}

/// Budget-pressure `VecDeque` shrink with `2x` hysteresis: only shrinks when capacity strictly
/// exceeds `2 * max(len, floor)`, leaving `1.25x` growth headroom and preserving at least `floor`
/// slots.
#[doc(hidden)] pub fn shrink_deque_hysteresis<T>(deque: &mut VecDeque<T>, floor: usize) {
    let base = deque.len().max(floor);
    if deque.capacity() > base.saturating_mul(2) {
        deque.shrink_to(base.saturating_add(base / 4).max(floor));
    }
}

#[inline]
#[doc(hidden)] pub fn vec_bytes<T>(vec: &Vec<T>) -> usize {
    vec.capacity().saturating_mul(size_of::<T>())
}

/// Interned element name on a [`Tape`] or [`Clip`](super::Clip).
///
/// Static `El::trace_name` labels and empty/redacted slots borrow `&'static str` with zero heap
/// allocation; dynamic keys and paths freeze into an exact-fit `Box<str>` with zero `String`
/// capacity-doubling slack.
#[derive(Clone, Debug, Eq)]
#[doc(hidden)] pub enum TapeName {
    Static(&'static str),
    Dyn(Box<str>),
}

const _: () = assert!(size_of::<TapeName>() <= size_of::<String>());

impl TapeName {
    #[doc(hidden)] pub const EMPTY: Self = Self::Static("");

    #[inline]
    #[doc(hidden)] pub fn from_str(s: &str) -> Self {
        if s.is_empty() {
            Self::EMPTY
        } else {
            Self::Dyn(Box::from(s))
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn from_dyn(mut s: String) -> Self {
        if s.is_empty() {
            if s.capacity() > 0 {
                wipe(&mut s);
            }
            Self::EMPTY
        } else if s.capacity() != s.len() {
            let boxed: Box<str> = Box::from(s.as_str());
            wipe(&mut s);
            Self::Dyn(boxed)
        } else {
            Self::Dyn(s.into_boxed_str())
        }
    }

    #[inline]
    #[doc(hidden)] pub fn as_str(&self) -> &str {
        match self {
            Self::Static(s) => s,
            Self::Dyn(b) => b,
        }
    }

    /// Exact Rust-heap bytes owned by this name (`0` for static/empty, `len` for dynamic `Box<str>`).
    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Static(_) => 0,
            Self::Dyn(b) => b.len(),
        }
    }

    /// Volatile-zeroizes any dynamic heap buffer and resets this slot to [`Self::EMPTY`].
    #[inline]
    #[doc(hidden)] pub fn zeroize_and_clear(&mut self) {
        if let Self::Dyn(boxed) = std::mem::replace(self, Self::EMPTY) {
            let mut s = String::from(boxed);
            wipe(&mut s);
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
#[doc(hidden)] pub enum RecState {
    NeedsSync,
    Synced {
        writer_id: u64,
        viewport_bits: (u32, u32),
    },
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum RecEvent {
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
    #[doc(hidden)] pub fn step(&mut self, event: RecEvent) {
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
    #[doc(hidden)] pub fn is_paused(self) -> bool {
        matches!(self, RecState::Paused)
    }
}
