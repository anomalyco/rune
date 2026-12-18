//! Thread-local deferred-fingerprint splice burst state for [`TextEdit`].
//!
//! Keeps [`EditRevision`] and [`TextEdit`] unchanged in size while allowing a coalesced drain of
//! consecutive plain-text edits on one focused field to hash live bytes once on the first mutating
//! splice, compose adjacent/overlapping splice ranges in O(1), and publish a single combined
//! [`LastEdit`] on flush. Any divergence in model identity, struct address, buffer `(ptr, cap,
//! len)`, or revision, as well as non-adjacent edits, overflow, secure mode, or cancellation,
//! fails closed with `last_edit() == None`.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::num::NonZeroU64;

use super::*;

#[derive(Clone, Copy)]
enum BurstProgress {
    Armed,
    Active {
        base_rev: u64,
        base_hash: u64,
        base_len: usize,
        range: Option<(usize, usize, usize)>,
    },
}

#[derive(Clone, Copy)]
struct ActiveBurst {
    token: NonZeroU64,
    model_id: u64,
    edit_addr: usize,
    text_ptr: usize,
    text_cap: usize,
    text_len: usize,
    cur_rev: u64,
    progress: BurstProgress,
}

impl ActiveBurst {
    #[inline]
    fn same_edit(self, edit: &TextEdit) -> bool {
        self.model_id == edit.identity.id() && self.edit_addr == std::ptr::from_ref(edit).addr()
    }

    #[inline]
    fn matches(self, edit: &TextEdit) -> bool {
        self.same_edit(edit)
            && self.text_ptr == edit.text.as_ptr().addr()
            && self.text_cap == edit.text.capacity()
            && self.text_len == edit.text.len()
            && self.cur_rev == edit.content_rev.get()
    }
}

thread_local! {
    static NEXT_BURST_TOKEN: Cell<u64> = const { Cell::new(1) };
    static ACTIVE_BURST: Cell<Option<ActiveBurst>> = const { Cell::new(None) };
    #[cfg(any(test, debug_assertions))]
    static SPLICE_FINGERPRINT_PAIRS: Cell<usize> = const { Cell::new(0) };
}

#[inline]
fn alloc_burst_token() -> NonZeroU64 {
    NEXT_BURST_TOKEN.with(|cell| {
        let mut id = cell.get();
        if id == 0 {
            id = 1;
        }
        let next = id.wrapping_add(1);
        cell.set(if next == 0 { 1 } else { next });
        NonZeroU64::new(id).expect("non-zero burst token")
    })
}

#[inline]
pub(crate) fn note_splice_fingerprint_pair() {
    #[cfg(any(test, debug_assertions))]
    SPLICE_FINGERPRINT_PAIRS.with(|c| c.set(c.get().saturating_add(1)));
}

#[inline]
fn compose_adjacent_splice(
    (a1, r1, i1): (usize, usize, usize),
    a2: usize,
    r2: usize,
    i2: usize,
) -> Option<(usize, usize, usize)> {
    let p1_end = a1.checked_add(i1)?;
    let p2_end = a2.checked_add(r2)?;
    if a2 > p1_end || p2_end < a1 {
        return None;
    }
    let at = a1.min(a2);
    let removed = r1
        .checked_add(a1 - at)?
        .checked_add(p2_end.saturating_sub(p1_end))?;
    let inserted = a2
        .saturating_sub(a1)
        .checked_add(i2)?
        .checked_add(p1_end.saturating_sub(p2_end))?;
    let _ = (
        u32::try_from(at).ok()?,
        u32::try_from(removed).ok()?,
        u32::try_from(inserted).ok()?,
    );
    Some((at, removed, inserted))
}

impl TextEdit {
    /// Arms a thread-local deferred-fingerprint splice burst on `self` when the caller holds a
    /// stable single-caret, non-secure, non-composing focused field across multiple queued plain
    /// text edits. Returns `None` if ineligible or if another burst is already active on this
    /// thread. Callers must pair every returned token with [`Self::finish_edit_burst`] or
    /// [`Self::cancel_edit_burst`] (e.g. via a `Drop` guard) before returning control to app code.
    #[doc(hidden)]
    pub fn begin_edit_burst(&mut self) -> Option<NonZeroU64> {
        if self.secure || self.is_composing() || !self.secondary.is_empty() {
            return None;
        }
        if ACTIVE_BURST.get().is_some() {
            return None;
        }
        let token = alloc_burst_token();
        ACTIVE_BURST.set(Some(ActiveBurst {
            token,
            model_id: self.identity.id(),
            edit_addr: std::ptr::from_ref(self).addr(),
            text_ptr: self.text.as_ptr().addr(),
            text_cap: self.text.capacity(),
            text_len: self.text.len(),
            cur_rev: self.content_rev.get(),
            progress: BurstProgress::Armed,
        }));
        Some(token)
    }

    /// Records `a..b -> s` inside the active thread-local edit burst for `self`, hashing the live
    /// pre-burst bytes once on the first mutating splice and composing adjacent/overlapping ranges
    /// without computing intermediate full-document fingerprints. Returns `false` if no matching
    /// burst is active (clearing a stale burst for the same model/address if its buffer or revision
    /// diverged).
    pub(crate) fn try_splice_in_burst(&mut self, a: usize, b: usize, s: &str) -> bool {
        let Some(mut burst) = ACTIVE_BURST.get() else {
            return false;
        };
        if !burst.matches(self) {
            if burst.same_edit(self) {
                ACTIVE_BURST.set(None);
            }
            return false;
        }
        if self.secure {
            ACTIVE_BURST.set(None);
            return false;
        }
        ACTIVE_BURST.set(None);
        let removed = b - a;
        let inserted = s.len();
        let next_progress = match burst.progress {
            BurstProgress::Armed => {
                let base_hash = fx_hash_bytes(self.text.as_bytes());
                note_splice_fingerprint_pair();
                let range = match (
                    u32::try_from(a),
                    u32::try_from(removed),
                    u32::try_from(inserted),
                ) {
                    (Ok(_), Ok(_), Ok(_)) => Some((a, removed, inserted)),
                    _ => None,
                };
                BurstProgress::Active {
                    base_rev: burst.cur_rev,
                    base_hash,
                    base_len: self.text.len(),
                    range,
                }
            }
            BurstProgress::Active {
                base_rev,
                base_hash,
                base_len,
                range,
            } => BurstProgress::Active {
                base_rev,
                base_hash,
                base_len,
                range: range.and_then(|prev| compose_adjacent_splice(prev, a, removed, inserted)),
            },
        };
        if let Some(new_len) = (self.text.len() - removed).checked_add(inserted) {
            self.reserve_for_text_len(new_len);
        }
        self.text.replace_range(a..b, s);
        self.content_rev.bump();
        burst.text_ptr = self.text.as_ptr().addr();
        burst.text_cap = self.text.capacity();
        burst.text_len = self.text.len();
        burst.cur_rev = self.content_rev.get();
        burst.progress = next_progress;
        ACTIVE_BURST.set(Some(burst));
        true
    }

    /// Finalizes the edit burst identified by `token`, computing the single final fingerprint and
    /// publishing the combined [`LastEdit`] when every splice remained adjacent/overlapping and
    /// buffer identity/revision stayed intact. Non-adjacent, overflowed, or diverged bursts clear
    /// cleanly with `last_edit() == None`.
    #[doc(hidden)]
    pub fn finish_edit_burst(&mut self, token: NonZeroU64) {
        let Some(burst) = ACTIVE_BURST.get() else {
            return;
        };
        if burst.token != token {
            return;
        }
        ACTIVE_BURST.set(None);
        if !burst.matches(self) || self.secure {
            return;
        }
        let BurstProgress::Active {
            base_rev,
            base_hash,
            base_len,
            range: Some((at, removed, inserted)),
        } = burst.progress
        else {
            return;
        };
        let new_len = self.text.len();
        let Some(after_removed) = at.checked_add(removed) else {
            return;
        };
        let Some(after_inserted) = at.checked_add(inserted) else {
            return;
        };
        if burst.cur_rev == base_rev
            || after_removed > base_len
            || after_inserted > new_len
            || base_len - removed + inserted != new_len
            || !self.text.is_char_boundary(at)
            || !self.text.is_char_boundary(after_inserted)
        {
            return;
        }
        let final_hash = fx_hash_bytes(self.text.as_bytes());
        self.content_rev.set_burst_splice(
            base_rev, base_hash, final_hash, at, removed, inserted, new_len,
        );
    }

    /// Flushes any active edit burst bound to `self` before invoking application callbacks or
    /// focus/composition transitions.
    #[doc(hidden)]
    #[inline]
    pub fn flush_active_edit_burst(&mut self) {
        if let Some(burst) = ACTIVE_BURST.get()
            && burst.same_edit(self)
        {
            self.finish_edit_burst(burst.token);
        }
    }

    /// Cancels an active edit burst matching `token` without publishing a combined [`LastEdit`].
    #[doc(hidden)]
    #[inline]
    pub fn cancel_edit_burst(token: NonZeroU64) {
        if let Some(burst) = ACTIVE_BURST.get()
            && burst.token == token
        {
            ACTIVE_BURST.set(None);
        }
    }

    /// Returns and resets the thread-local count of splice fingerprint pairs executed (one per
    /// unbatched splice, one per mutating edit burst).
    #[cfg(any(test, debug_assertions))]
    #[doc(hidden)]
    #[inline]
    pub fn take_splice_fingerprint_pairs() -> usize {
        SPLICE_FINGERPRINT_PAIRS.replace(0)
    }
}
