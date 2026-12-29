//! Streaming word-reveal phase state, commit reconciliation, orphan capping and frame stepping.
use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;

use super::*;
use crate::runtime::rest::{
    hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook, shrink_clear, shrink_set,
};

/// `reveals_kept` length above which [`MotionState::cap_reveals`] builds a SipHash lookup set.
pub(in crate::runtime::motion) const KEPT_INDEX_THRESHOLD: usize = 16;
/// Logical entry floor retained per pooled buffer after an active thread trim hook fires.
pub(in crate::runtime::motion) const ACTIVE_TRIM_CAP: usize = 32;
/// Logical entry ceiling retained per pooled buffer between calls in steady state.
pub(in crate::runtime::motion) const MAX_RETAINED_CAP: usize = 512;

/// Reusable SipHash membership set and orphan buffer for [`MotionState::cap_reveals`].
#[derive(Default)]
pub(in crate::runtime::motion) struct CapRevealsScratch {
    pub(in crate::runtime::motion) kept_set: std::collections::HashSet<NodeId>,
    pub(in crate::runtime::motion) gone: Vec<NodeId>,
}

rune_core::tls::thread_local! {
    pub(in crate::runtime::motion) static CAP_REVEALS_SCRATCH: RefCell<Option<CapRevealsScratch>> =
        const { RefCell::new(None) };
    pub(in crate::runtime::motion) static CAP_REVEALS_REST_EPOCH: Cell<u64> =
        const { Cell::new(0) };
    static CAP_REVEALS_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn take_scratch() -> Option<CapRevealsScratch> {
    CAP_REVEALS_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

#[inline]
fn bump_rest_epoch() -> Option<u64> {
    CAP_REVEALS_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok()
}

#[inline]
fn clear_and_cap_scratch(scratch: &mut CapRevealsScratch, max_cap: usize) -> bool {
    let hash_bound = hash_usable_cap(max_cap);
    scratch.kept_set.clear();
    shrink_set(&mut scratch.kept_set, max_cap);
    if scratch.kept_set.capacity() > hash_bound {
        scratch.kept_set = std::collections::HashSet::new();
    }
    shrink_clear(&mut scratch.gone, max_cap);
    if scratch.gone.capacity() > max_cap {
        scratch.gone = Vec::new();
    }
    scratch.kept_set.capacity() > 0 || scratch.gone.capacity() > 0
}

pub(in crate::runtime::motion) fn park_scratch(scratch: CapRevealsScratch, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    CAP_REVEALS_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && CAP_REVEALS_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_cap_reveals_scratch() {
    let epoch = bump_rest_epoch();
    let Some(mut scratch) = take_scratch() else { return };
    let Some(epoch) = epoch else {
        drop(scratch);
        return;
    };
    if clear_and_cap_scratch(&mut scratch, ACTIVE_TRIM_CAP) {
        park_scratch(scratch, epoch);
    }
}

fn release_cap_reveals_scratch() {
    bump_rest_epoch();
    let evicted = take_scratch();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_cap_reveals_hooks() {
    register_thread_trim_hook(trim_cap_reveals_scratch);
    register_thread_rest_hook(release_cap_reveals_scratch);
}

struct CapRevealsScratchGuard {
    scratch: CapRevealsScratch,
    rest_epoch: u64,
}

impl Drop for CapRevealsScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking()
            || (self.scratch.kept_set.capacity() == 0 && self.scratch.gone.capacity() == 0)
        {
            return;
        }
        let stale_epoch = self.rest_epoch.wrapping_add(1);
        if CAP_REVEALS_REST_EPOCH.try_with(Cell::get).unwrap_or(stale_epoch) != self.rest_epoch {
            return;
        }
        let mut scratch = std::mem::take(&mut self.scratch);
        if clear_and_cap_scratch(&mut scratch, MAX_RETAINED_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

pub(in crate::runtime::motion) fn with_cap_reveals_scratch<R>(
    f: impl FnOnce(&mut CapRevealsScratch) -> R,
) -> R {
    if !CAP_REVEALS_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_cap_reveals_hooks();
    }
    let rest_epoch = CAP_REVEALS_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut scratch = take_scratch().unwrap_or_default();
    scratch.kept_set.clear();
    scratch.gone.clear();
    let mut guard = CapRevealsScratchGuard { scratch, rest_epoch };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

impl MotionState {
    #[inline]
    #[doc(hidden)] pub fn has_reveal(&self, id: NodeId) -> bool {
        !self.reveals.is_empty() && self.reveals.contains_key(&id)
    }

    #[inline]
    #[doc(hidden)] pub fn reveals_is_empty(&self) -> bool {
        self.reveals.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn reveal_fading(&self, id: NodeId) -> bool {
        !self.reveals.is_empty() && self.reveals.get(&id).is_some_and(RevealPhase::fading)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn reveal_caught_up(&self, id: NodeId, len: usize) -> bool {
        self.reveals.get(&id).is_some_and(|r| r.caught_up(len))
    }

    #[inline]
    #[doc(hidden)] pub fn reveal_caught_up_content(&self, id: NodeId, content: &str) -> bool {
        self.reveals.get(&id).is_some_and(|r| r.caught_up_content(content))
    }

    #[inline]
    #[doc(hidden)] pub fn reveal_fade(&self, id: NodeId) -> Option<reveal_phase::Fade<'_>> {
        self.reveals.get(&id).and_then(RevealPhase::fade)
    }

    #[inline]
    #[doc(hidden)] pub fn remove_reveal(&mut self, id: NodeId) {
        self.reveals.remove(&id);
    }

    #[inline]
    #[doc(hidden)] pub fn reveal_fps(&self) -> f32 {
        self.reveal_fps
    }

    #[inline]
    #[doc(hidden)] pub fn set_reveal_fps(&mut self, fps: f32) {
        self.reveal_fps = crate::runtime::api::RuntimeConfig::<()>::normalize_reveal_fps(fps);
    }

    /// Largest remaining reveal fade fraction (`0.0..=1.0`) among running reveals in `ri`'s subtree.
    #[doc(hidden)] pub fn subtree_reveal_remaining(
        &self,
        tree: &crate::runtime::types::TreeState,
        scene: &Scene,
        time_scale: f32,
        ri: usize,
    ) -> f32 {
        if self.reveals.is_empty() || time_scale <= 0.0 {
            return 0.0;
        }
        let store = scene.store();
        let mut rem = 0.0_f32;
        let root_present = tree.is_present(ri);
        let mut cur = tree.walk_preorder_skip(ri);
        while let Some(j) = cur.next() {
            if root_present && tree.is_exiting(j) {
                cur.skip_subtree(j);
                continue;
            }
            let nid = tree.node(j).id;
            if let Some(fade) = self.reveal_fade(nid)
                && store.node_time_scale(nid) > 0.0
            {
                rem = rem.max(fade.remaining(store.node_time(nid)));
                if rem >= 0.999 {
                    return 1.0;
                }
            }
        }
        rem
    }

    /// Whether any reveal still has fading words on a running clock.
    #[inline]
    #[doc(hidden)] pub fn has_fading_reveals(&self, scene: &Scene) -> bool {
        if self.reveals.is_empty() {
            return false;
        }
        let store = scene.store();
        self.reveals
            .iter()
            .any(|(id, st)| st.fading() && store.node_time_scale(*id) > 0.0)
    }

    /// Advances all reveal phases against `scene`'s node clocks; returns `(any_fading, any_finished)`.
    #[doc(hidden)] pub fn reveals_active(&mut self, scene: &Scene) -> (bool, bool) {
        if self.reveals.is_empty() {
            return (false, false);
        }
        let store = scene.store();
        let (mut any, mut finished) = (false, false);
        for (id, st) in self.reveals.iter_mut() {
            let was_fading = st.fading();
            let now = store.node_time(*id);
            st.step(RevealEvent::Tick { now });
            let fading = st.fading();
            finished |= was_fading && !fading;
            any |= fading && store.node_time_scale(*id) > 0.0;
        }
        (any, finished)
    }

    /// Commits streaming word reveal state for node `id` during `apply`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn commit_reveal(
        &mut self,
        id: NodeId,
        content: &str,
        fade: f32,
        unit: crate::el::RevealUnit,
        now: f64,
        time_scaled: bool,
        was_present: bool,
        // This commit snaps its own changes (`Tx::instant`, `Tx::settle`), so a live text's
        // rewrite shows whole. An unprompted commit snaps layout but still fades appended words.
        snapped: bool,
        unprompted: bool,
        virtual_mount: bool,
        reduced_motion: bool,
    ) {
        // A text that has never faded here starts level with its content, or at none when
        // it is entering. A state that outlived its node (an instant parent unmount keeps
        // the reveal, and its path, for the child's return) keeps its words.
        let mounted_late = !was_present && !snapped && !unprompted && !virtual_mount;
        let (st, vacant) = match self.reveals.entry(id) {
            Entry::Occupied(st) => (st.into_mut(), false),
            Entry::Vacant(st) => {
                let shown = if mounted_late { 0 } else { content.len() };
                let prefix_hash = reveal_phase::prefix_hash(&content.as_bytes()[..shown]);
                (st.insert(RevealPhase::Idle { shown, prefix_hash }), true)
            }
        };
        let shown = st.shown();
        // Zero explicitly lands the whole prefix, including any fade kept across an unmount.
        let arrival = if fade == 0.0
            || snapped
            || (!was_present && virtual_mount)
            || content.len() < shown
            || !content.is_char_boundary(shown)
            || (!vacant && reveal_phase::prefix_hash(&content.as_bytes()[..shown]) != st.prefix_hash())
        {
            Arrival::Replaced
        } else if !vacant {
            Arrival::Kept
        } else if mounted_late {
            Arrival::Entering
        } else {
            Arrival::Landed
        };
        let chain = if time_scaled {
            None
        } else {
            Some(&self.reveal_chain)
        };
        let effects = st.step(RevealEvent::Commit {
            content,
            fade,
            unit,
            arrival,
            chain,
            now,
            reduced_motion,
        });
        for effect in effects {
            match effect {
                RevealEffect::Started(at) => self.reveal_chain.started(at),
            }
        }
    }

    /// Keeps at most the newest `limit` reveal states for texts that have left `node_index`,
    /// dropping the oldest first.
    #[doc(hidden)] pub fn cap_reveals(&mut self, node_index: &NodeIndex, limit: usize) {
        if self.reveals.is_empty() {
            shrink_clear(&mut self.reveals_kept, 0);
            return;
        }
        // A text's reveal state and the id its path maps to outlive the node, so a keyed child
        // that comes back under its old path keeps its words (r349). Nodes dropped during an
        // instant parent unmount leave their reveal behind, so bound those orphans here.
        let kept = &mut self.reveals_kept;
        let reveals = &mut self.reveals;
        kept.retain(|id| reveals.contains_key(id) && !node_index.contains_key(id));
        debug_assert!(kept.len() <= reveals.len());
        // `kept` holds distinct keys still in `reveals`, so equality means no new orphans exist.
        if reveals.len() > kept.len() {
            with_cap_reveals_scratch(|scratch| {
                let CapRevealsScratch { kept_set, gone } = scratch;
                let use_set = kept.len() > KEPT_INDEX_THRESHOLD;
                if use_set {
                    kept_set.clear();
                    kept_set.reserve(kept.len());
                    kept_set.extend(kept.iter().copied());
                }
                gone.clear();
                for &id in reveals.keys() {
                    if node_index.contains_key(&id) {
                        continue;
                    }
                    let in_kept = if use_set { kept_set.contains(&id) } else { kept.contains(&id) };
                    if !in_kept {
                        gone.push(id);
                    }
                }
                if !gone.is_empty() {
                    rune_core::sort::small_sort_unstable_by(gone.as_mut_slice(), |a, b| b < a);
                    kept.splice(0..0, gone.drain(..));
                }
            });
        }
        if kept.len() > limit {
            for id in kept.drain(limit..) {
                reveals.remove(&id);
            }
        }
        if reveals.is_empty() {
            shrink_clear(kept, 0);
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn reveals_map(&self) -> &HashMap<NodeId, RevealPhase> {
        &self.reveals
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn set_reveal_for_test(&mut self, id: NodeId, phase: RevealPhase) {
        self.reveals.insert(id, phase);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn clear_reveals_for_test(&mut self) {
        self.reveals.clear();
        self.reveal_chain = RevealChain::default();
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn reveals_kept_len(&self) -> usize {
        self.reveals_kept.len()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn reveal_chain_until(&self) -> f64 {
        self.reveal_chain.until()
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime::motion) fn reveals_kept_slice(&self) -> &[NodeId] {
        &self.reveals_kept
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime::motion) fn reveals_kept_capacity(&self) -> usize {
        self.reveals_kept.capacity()
    }
}
