//! Deterministic stepped seek barrier tracking video decoder, image, and font readiness for a
//! target integer frame.

use super::{FrameIndex, RationalTime};
use std::fmt;

/// Category of asynchronous resource gated by a stepped [`FrameBarrier`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum ReadinessKind {
    /// Active video decoder producing a decoded picture for the target frame.
    VideoDecoder,
    /// Image asset being decoded or uploaded for the target frame.
    Image,
    /// Font face or glyph shaping/rasterization work needed for the target frame.
    Font,
}

impl fmt::Display for ReadinessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VideoDecoder => f.write_str("video decoder"),
            Self::Image => f.write_str("image"),
            Self::Font => f.write_str("font"),
        }
    }
}

/// Immutable receipt returned when entering or seeking a stepped frame.
///
/// Each seek assigns a unique monotonic `generation` so late completions from superseded frames
/// cannot satisfy a newer barrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SeekReceipt {
    frame: FrameIndex,
    presentation_time: RationalTime,
    generation: u64,
}

impl SeekReceipt {
    /// Creates a receipt for `(frame, presentation_time, generation)`.
    #[must_use]
    pub(crate) const fn new(
        frame: FrameIndex,
        presentation_time: RationalTime,
        generation: u64,
    ) -> Self {
        Self {
            frame,
            presentation_time,
            generation,
        }
    }

    /// Target integer frame index for this seek.
    #[must_use]
    pub const fn frame(self) -> FrameIndex {
        self.frame
    }

    /// Exact rational presentation timestamp (`frame * den / num` seconds).
    #[must_use]
    pub const fn presentation_time(self) -> RationalTime {
        self.presentation_time
    }

    /// Monotonic seek generation identifying this barrier instance.
    #[must_use]
    pub const fn generation(self) -> u64 {
        self.generation
    }
}

/// Token issued by [`FrameBarrier::register`] (or [`FrameClock::register_readiness`](super::FrameClock::register_readiness))
/// representing one resource that must settle before the target frame can be presented or exported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReadinessToken {
    id: u64,
    generation: u64,
    frame: FrameIndex,
    kind: ReadinessKind,
}

impl ReadinessToken {
    /// Barrier-local token identifier (`>= 1`).
    #[must_use]
    pub const fn id(self) -> u64 {
        self.id
    }

    /// Seek generation this token belongs to.
    #[must_use]
    pub const fn generation(self) -> u64 {
        self.generation
    }

    /// Target frame index this token belongs to.
    #[must_use]
    pub const fn frame(self) -> FrameIndex {
        self.frame
    }

    /// Resource category gated by this token.
    #[must_use]
    pub const fn kind(self) -> ReadinessKind {
        self.kind
    }
}

/// Current settlement status of a [`FrameBarrier`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarrierStatus {
    /// One or more registered resources are still pending.
    Pending {
        /// Number of tokens still unsettled.
        remaining: usize,
    },
    /// Every registered resource for the target frame settled cleanly.
    Ready,
    /// At least one registered resource failed.
    Failed {
        /// Number of tokens that reported failure.
        failed: usize,
        /// Number of tokens still unsettled.
        remaining: usize,
    },
}

impl BarrierStatus {
    /// Returns `true` only when all registered resources settled cleanly with zero failures.
    #[must_use]
    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }

    /// Returns `true` while resources are still pending and none have failed.
    #[must_use]
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    /// Returns `true` when at least one resource failed.
    #[must_use]
    pub const fn is_failed(self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    /// Returns `true` when no pending tokens remain (either [`Ready`](Self::Ready) or
    /// [`Failed`](Self::Failed) with `remaining == 0`).
    #[must_use]
    pub const fn is_finished(self) -> bool {
        matches!(self, Self::Ready | Self::Failed { remaining: 0, .. })
    }
}

/// Result of resolving a [`ReadinessToken`] against a [`FrameBarrier`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenResolution {
    /// Token matched the active barrier and transitioned from pending to ready or failed.
    Applied(BarrierStatus),
    /// Token matched the active barrier but was already resolved earlier.
    Duplicate(BarrierStatus),
    /// Token belonged to a superseded seek generation or unknown barrier and was ignored.
    Stale,
}

impl TokenResolution {
    /// Returns `true` when the token was ignored as stale.
    #[must_use]
    pub const fn is_stale(self) -> bool {
        matches!(self, Self::Stale)
    }

    /// Returns the resulting [`BarrierStatus`] when the token matched the active barrier.
    #[must_use]
    pub const fn status(self) -> Option<BarrierStatus> {
        match self {
            Self::Applied(status) | Self::Duplicate(status) => Some(status),
            Self::Stale => None,
        }
    }
}

/// Failure details recorded for a [`ReadinessToken`] on a [`FrameBarrier`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BarrierFailure {
    token: ReadinessToken,
    reason: String,
}

impl BarrierFailure {
    /// Token whose resource failed.
    #[must_use]
    pub const fn token(&self) -> ReadinessToken {
        self.token
    }

    /// Diagnostic failure message reported by the resource subsystem.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EntryState {
    Pending,
    Ready,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BarrierEntry {
    token: ReadinessToken,
    state: EntryState,
}

/// Readiness barrier for a single stepped frame seek.
///
/// Tracks every registered video decoder, image, and font token for `(frame, generation)` and
/// reports [`BarrierStatus::Ready`] only once every registered token has settled cleanly.
#[derive(Clone, Debug)]
pub struct FrameBarrier {
    receipt: SeekReceipt,
    next_token_id: u64,
    entries: Vec<BarrierEntry>,
    pending_count: usize,
    ready_count: usize,
    failed_count: usize,
}

impl FrameBarrier {
    /// Creates an empty barrier for `(frame, presentation_time, generation)`.
    #[must_use]
    pub const fn new(
        frame: FrameIndex,
        presentation_time: RationalTime,
        generation: u64,
    ) -> Self {
        Self {
            receipt: SeekReceipt::new(frame, presentation_time, generation),
            next_token_id: 1,
            entries: Vec::new(),
            pending_count: 0,
            ready_count: 0,
            failed_count: 0,
        }
    }

    /// Immutable seek receipt for this barrier.
    #[must_use]
    pub const fn receipt(&self) -> SeekReceipt {
        self.receipt
    }

    /// Target integer frame index.
    #[must_use]
    pub const fn frame(&self) -> FrameIndex {
        self.receipt.frame
    }

    /// Exact rational presentation timestamp of [`frame`](Self::frame).
    #[must_use]
    pub const fn presentation_time(&self) -> RationalTime {
        self.receipt.presentation_time
    }

    /// Monotonic seek generation of this barrier.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.receipt.generation
    }

    /// Registers a required resource of `kind` and returns its [`ReadinessToken`].
    #[must_use]
    pub fn register(&mut self, kind: ReadinessKind) -> ReadinessToken {
        let id = self.next_token_id;
        self.next_token_id = self.next_token_id.saturating_add(1);
        let token = ReadinessToken {
            id,
            generation: self.receipt.generation,
            frame: self.receipt.frame,
            kind,
        };
        self.entries.push(BarrierEntry {
            token,
            state: EntryState::Pending,
        });
        self.pending_count += 1;
        token
    }

    /// Registers a batch of required resources and returns their tokens in matching order.
    #[must_use]
    pub fn register_many(&mut self, kinds: &[ReadinessKind]) -> Vec<ReadinessToken> {
        let mut tokens = Vec::with_capacity(kinds.len());
        for &kind in kinds {
            tokens.push(self.register(kind));
        }
        tokens
    }

    /// Marks `token` as settled and ready.
    ///
    /// Stale tokens from earlier seeks are ignored ([`TokenResolution::Stale`]); duplicate
    /// resolutions are idempotent ([`TokenResolution::Duplicate`]).
    #[must_use]
    pub fn mark_ready(&mut self, token: ReadinessToken) -> TokenResolution {
        let Some(entry) = self.entry_mut(token) else {
            return TokenResolution::Stale;
        };
        match entry.state {
            EntryState::Pending => {
                entry.state = EntryState::Ready;
                self.pending_count = self.pending_count.saturating_sub(1);
                self.ready_count += 1;
                TokenResolution::Applied(self.status())
            }
            EntryState::Ready | EntryState::Failed(_) => TokenResolution::Duplicate(self.status()),
        }
    }

    /// Marks `token` as failed with `reason`.
    ///
    /// Prevents the barrier from stalling indefinitely when a decoder, image, or font fails while
    /// keeping [`is_ready`](Self::is_ready) `false`.
    #[must_use]
    pub fn mark_failed(
        &mut self,
        token: ReadinessToken,
        reason: impl Into<String>,
    ) -> TokenResolution {
        let Some(entry) = self.entry_mut(token) else {
            return TokenResolution::Stale;
        };
        match entry.state {
            EntryState::Pending => {
                entry.state = EntryState::Failed(reason.into());
                self.pending_count = self.pending_count.saturating_sub(1);
                self.failed_count += 1;
                TokenResolution::Applied(self.status())
            }
            EntryState::Ready | EntryState::Failed(_) => TokenResolution::Duplicate(self.status()),
        }
    }

    /// Current settlement status across all registered resources.
    #[must_use]
    pub const fn status(&self) -> BarrierStatus {
        if self.failed_count > 0 {
            BarrierStatus::Failed {
                failed: self.failed_count,
                remaining: self.pending_count,
            }
        } else if self.pending_count > 0 {
            BarrierStatus::Pending {
                remaining: self.pending_count,
            }
        } else {
            BarrierStatus::Ready
        }
    }

    /// Returns `true` only when every registered resource has settled cleanly.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        self.status().is_ready()
    }

    /// Returns `true` when zero resources remain pending (either ready or all failed/settled).
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        self.status().is_finished()
    }

    /// Number of registered tokens still pending.
    #[must_use]
    pub const fn pending_count(&self) -> usize {
        self.pending_count
    }

    /// Number of registered tokens that settled cleanly.
    #[must_use]
    pub const fn ready_count(&self) -> usize {
        self.ready_count
    }

    /// Number of registered tokens that failed.
    #[must_use]
    pub const fn failed_count(&self) -> usize {
        self.failed_count
    }

    /// Total number of tokens registered on this barrier.
    #[must_use]
    pub fn total_count(&self) -> usize {
        self.entries.len()
    }

    /// Number of still-pending tokens of a specific [`ReadinessKind`].
    #[must_use]
    pub fn pending_by_kind(&self, kind: ReadinessKind) -> usize {
        self.entries
            .iter()
            .filter(|entry| {
                entry.token.kind == kind && matches!(entry.state, EntryState::Pending)
            })
            .count()
    }

    /// Collects all failures recorded on this barrier.
    #[must_use]
    pub fn failures(&self) -> Vec<BarrierFailure> {
        self.entries
            .iter()
            .filter_map(|entry| match &entry.state {
                EntryState::Failed(reason) => Some(BarrierFailure {
                    token: entry.token,
                    reason: reason.clone(),
                }),
                EntryState::Pending | EntryState::Ready => None,
            })
            .collect()
    }

    fn entry_mut(&mut self, token: ReadinessToken) -> Option<&mut BarrierEntry> {
        if token.generation != self.receipt.generation || token.frame != self.receipt.frame {
            return None;
        }
        let index = token.id.checked_sub(1).and_then(|i| usize::try_from(i).ok())?;
        let entry = self.entries.get_mut(index)?;
        if entry.token == token {
            Some(entry)
        } else {
            None
        }
    }
}
