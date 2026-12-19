//! Streaming word-reveal phase state, commit reconciliation, orphan capping and frame stepping.
use std::collections::hash_map::Entry;

use super::*;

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

    /// Advances all reveal phases against `scene`'s node clocks; returns whether any are still fading.
    #[doc(hidden)] pub fn reveals_active(&mut self, scene: &Scene) -> bool {
        let store = scene.store();
        let mut any = false;
        for (id, st) in self.reveals.iter_mut() {
            let now = store.node_time(*id);
            st.step(RevealEvent::Tick { now });
            any |= st.fading() && store.node_time_scale(*id) > 0.0;
        }
        any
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
            self.reveals_kept.clear();
            return;
        }
        // A text's reveal state and the id its path maps to outlive the node, so a keyed child
        // that comes back under its old path keeps its words (r349). Nodes dropped during an
        // instant parent unmount leave their reveal behind, so bound those orphans here.
        let mut kept = std::mem::take(&mut self.reveals_kept);
        kept.retain(|id| self.reveals.contains_key(id) && !node_index.contains_key(id));
        let mut gone: Vec<NodeId> = self
            .reveals
            .keys()
            .copied()
            .filter(|id| !node_index.contains_key(id) && !kept.contains(id))
            .collect();
        if !gone.is_empty() {
            rune_core::sort::small_sort_unstable_by(&mut gone, |a, b| b < a);
            gone.append(&mut kept);
            kept = gone;
        }
        if kept.len() > limit {
            for id in kept.split_off(limit) {
                self.reveals.remove(&id);
            }
        }
        self.reveals_kept = kept;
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
}
