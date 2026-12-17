//! Metal purgeable-state helpers for retained partial-damage textures (`MTLPurgeableState`).
//!
//! Marks confirmed GPU-idle retained textures `Volatile` so macOS/iOS can reclaim their backing
//! pages under memory pressure without evicting the `wgpu::Texture` handle, and promotes them
//! back to `NonVolatile` before reuse or encoding. Never mark a texture `Volatile` while a prior
//! command buffer referencing it may still be in flight. When promotion reports
//! `PurgeableState::Empty`, the OS discarded the texture's pixels, so callers drop the texture and
//! reset to `RetainedState::Cold` (preserving unfocused state) rather than sampling undefined data.

#![forbid(unsafe_code)]

use rune_gpu::{PurgeableState, set_texture_purgeable};

use super::Retained;

/// Outcome of promoting a retained texture back to [`PurgeableState::NonVolatile`] before reuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromoteResult {
    /// Backing storage is resident (or the backend has no purgeable texture support) and safe to
    /// sample/render.
    Resident,
    /// The OS reclaimed the backing pages while volatile (`PurgeableState::Empty`); the caller
    /// must discard the texture and treat retained content as `Cold`.
    Purged,
}

/// Classifies the previous [`PurgeableState`] returned by promoting a texture to `NonVolatile`.
#[inline]
pub const fn classify_promotion(prev: Option<PurgeableState>) -> PromoteResult {
    match prev {
        Some(PurgeableState::Empty) => PromoteResult::Purged,
        Some(PurgeableState::KeepCurrent | PurgeableState::NonVolatile | PurgeableState::Volatile)
        | None => PromoteResult::Resident,
    }
}

/// Marks `retained` (and its lazy `scroll_back` ping-pong texture, if allocated)
/// [`PurgeableState::Volatile`] on Apple Metal backends. No-op elsewhere.
#[inline]
pub fn mark_volatile(retained: &Retained) {
    let _ = set_texture_purgeable(&retained.texture, PurgeableState::Volatile);
    if let Some(back) = retained.scroll_back.as_ref() {
        let _ = set_texture_purgeable(&back.texture, PurgeableState::Volatile);
    }
    retained
        .hazards
        .volatile
        .store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Promotes `retained` back to [`PurgeableState::NonVolatile`] before reuse using `promote`
/// (injectable for deterministic unit tests across all platforms).
///
/// If `retained.scroll_back` was purged (`Empty`), drops only `scroll_back` so the main
/// `retained` texture can still be reused cleanly. If `retained.texture` itself was purged,
/// returns [`PromoteResult::Purged`] so the state machine retires it to `Cold`.
#[inline]
pub fn promote_with(
    retained: &mut Retained,
    mut promote: impl FnMut(&rune_gpu::Texture) -> Option<PurgeableState>,
) -> PromoteResult {
    retained
        .hazards
        .volatile
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let main = classify_promotion(promote(&retained.texture));
    if let Some(back) = retained.scroll_back.as_ref()
        && classify_promotion(promote(&back.texture)) == PromoteResult::Purged
    {
        retained.scroll_back = None;
    }
    main
}

/// Like [`promote_with`], fast-returning [`PromoteResult::Resident`] without invoking `promote`
/// when `retained` is not marked `Volatile`.
#[inline]
pub(crate) fn promote_non_volatile_with(
    retained: &mut Retained,
    promote: impl FnMut(&rune_gpu::Texture) -> Option<PurgeableState>,
) -> PromoteResult {
    if !retained
        .hazards
        .volatile
        .swap(false, std::sync::atomic::Ordering::Relaxed)
    {
        return PromoteResult::Resident;
    }
    promote_with(retained, promote)
}

/// Promotes `retained` (and any attached `scroll_back`) back to
/// [`PurgeableState::NonVolatile`] on Apple Metal backends, fast-returning
/// [`PromoteResult::Resident`] with zero Metal FFI while already non-volatile.
#[inline]
pub fn promote_non_volatile(retained: &mut Retained) -> PromoteResult {
    promote_non_volatile_with(retained, |tex| {
        set_texture_purgeable(tex, PurgeableState::NonVolatile)
    })
}

impl super::RetainedState {
    /// Promotes any allocated retained texture via `promote`; if reported `Empty`, retires it
    /// to `Cold` (preserving unfocused state) so purged backing storage is never sampled.
    pub fn promote_or_invalidate_with(
        &mut self,
        promote: impl FnMut(&rune_gpu::Texture) -> Option<PurgeableState>,
    ) -> Option<Retained> {
        let purged = self
            .as_allocated_mut()
            .is_some_and(|(r, _)| promote_with(r, promote) == PromoteResult::Purged);
        if purged {
            self.release_preserving_focus()
        } else {
            None
        }
    }

    /// Promotes any volatile allocated retained texture back to `NonVolatile` on Apple Metal
    /// backends, fast-returning `None` with zero Metal FFI while already non-volatile; if reported
    /// `Empty`, retires it to `Cold` (preserving unfocused state).
    pub fn promote_non_volatile_or_invalidate(&mut self) -> Option<Retained> {
        let purged = self
            .as_allocated_mut()
            .is_some_and(|(r, _)| promote_non_volatile(r) == PromoteResult::Purged);
        if purged {
            self.release_preserving_focus()
        } else {
            None
        }
    }
}
