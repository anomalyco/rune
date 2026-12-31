//! Bounded per-viewport `onScroll` deduplication/coalescing and `virtualList` `scrollToIndex` tracking.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use rune::ScrollPos;

use crate::ui::Callback;

pub(crate) const TRACK_CAP: usize = 1024;
const SCROLL_TO_CAP: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ScrollSnapshot {
    pub(crate) offset: [f32; 2],
    pub(crate) max: [f32; 2],
}

impl From<ScrollPos> for ScrollSnapshot {
    fn from(pos: ScrollPos) -> Self {
        ScrollSnapshot {
            offset: pos.offset,
            max: pos.max,
        }
    }
}

pub(crate) struct PendingScroll {
    pub(crate) cb: Rc<Callback>,
    pub(crate) key: Option<Rc<str>>,
    pub(crate) pos: ScrollPos,
    pub(crate) snap: ScrollSnapshot,
}

/// A pending `virtualList` `scrollToIndex` instruction applied on the next `Script::poll`.
pub(crate) struct PendingScrollTo {
    pub(crate) id: u64,
    pub(crate) surface: Rc<str>,
    pub(crate) track_key: String,
    pub(crate) list_key: String,
    pub(crate) row_key: String,
    pub(crate) inline: bool,
}

#[derive(Default)]
pub(crate) struct ScrollState {
    last: HashMap<Box<str>, (ScrollSnapshot, u64)>,
    pending: HashMap<Box<str>, PendingScroll>,
    order: VecDeque<Box<str>>,
    seq: u64,
    scroll_to_seq: u64,
    last_scroll_to: HashMap<String, usize>,
    pending_scroll_to: Vec<PendingScrollTo>,
    seen_versions: HashMap<Box<str>, u64>,
}

impl ScrollState {
    pub(crate) fn clear(&mut self) {
        self.last.clear();
        self.pending.clear();
        self.order.clear();
        self.seq = 0;
        self.scroll_to_seq = 0;
        self.last_scroll_to.clear();
        self.pending_scroll_to.clear();
        self.seen_versions.clear();
    }

    pub(crate) fn trim(&mut self) {
        fn shrink_map<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>, min_cap: usize) {
            if map.is_empty() {
                if map.capacity() > 0 {
                    map.shrink_to_fit();
                }
            } else {
                let cap = map.len().saturating_mul(2).max(min_cap);
                if map.capacity() > cap {
                    map.shrink_to(cap);
                }
            }
        }
        fn shrink_vec<T>(vec: &mut Vec<T>, min_cap: usize) {
            if vec.is_empty() {
                if vec.capacity() > 0 {
                    vec.shrink_to_fit();
                }
            } else {
                let cap = vec.len().saturating_mul(2).max(min_cap);
                if vec.capacity() > cap {
                    vec.shrink_to(cap);
                }
            }
        }
        fn shrink_deque<T>(deque: &mut VecDeque<T>, min_cap: usize) {
            if deque.is_empty() {
                if deque.capacity() > 0 {
                    deque.shrink_to_fit();
                }
            } else {
                let cap = deque.len().saturating_mul(2).max(min_cap);
                if deque.capacity() > cap {
                    deque.shrink_to(cap);
                }
            }
        }
        shrink_map(&mut self.last, 16);
        shrink_map(&mut self.pending, 8);
        shrink_deque(&mut self.order, 8);
        shrink_map(&mut self.last_scroll_to, 8);
        shrink_vec(&mut self.pending_scroll_to, 4);
        shrink_map(&mut self.seen_versions, 8);
    }

    /// Approximate Rust-heap bytes owned by scroll deduplication and pending scroll-to tables.
    pub(crate) fn retained_bytes(&self) -> usize {
        let mut bytes = self
            .last
            .capacity()
            .saturating_mul(std::mem::size_of::<(Box<str>, (ScrollSnapshot, u64))>() + 1)
            .saturating_add(
                self.pending
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(Box<str>, PendingScroll)>() + 1),
            )
            .saturating_add(
                self.order
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Box<str>>()),
            )
            .saturating_add(
                self.last_scroll_to
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(String, usize)>() + 1),
            )
            .saturating_add(
                self.pending_scroll_to
                    .capacity()
                    .saturating_mul(std::mem::size_of::<PendingScrollTo>()),
            );
        for k in self.last.keys() {
            bytes = bytes.saturating_add(k.len());
        }
        for k in self.pending.keys() {
            bytes = bytes.saturating_add(k.len());
        }
        for p in &self.order {
            bytes = bytes.saturating_add(p.len());
        }
        for k in self.last_scroll_to.keys() {
            bytes = bytes.saturating_add(k.capacity());
        }
        for p in &self.pending_scroll_to {
            bytes = bytes
                .saturating_add(p.track_key.capacity())
                .saturating_add(p.list_key.capacity())
                .saturating_add(p.row_key.capacity());
        }
        bytes
    }

    pub(crate) fn queue(
        &mut self,
        path: &str,
        cb: &Rc<Callback>,
        key: Option<&Rc<str>>,
        pos: ScrollPos,
    ) -> bool {
        let snap = ScrollSnapshot::from(pos);
        if let Some((last_snap, seq)) = self.last.get_mut(path)
            && *last_snap == snap
        {
            self.seq = self.seq.wrapping_add(1);
            *seq = self.seq;
            if self.pending.remove(path).is_some() {
                self.order.retain(|p| p.as_ref() != path);
            }
            return false;
        }
        if let Some(entry) = self.pending.get_mut(path) {
            let unchanged = entry.snap == snap;
            entry.cb = cb.clone();
            entry.key = key.cloned();
            entry.pos = pos;
            entry.snap = snap;
            return !unchanged;
        }
        if self.pending.len() >= TRACK_CAP
            && let Some(oldest) = self.order.pop_front()
        {
            self.pending.remove(&oldest);
        }
        let owned: Box<str> = path.into();
        self.order.push_back(owned.clone());
        self.pending.insert(
            owned,
            PendingScroll {
                cb: cb.clone(),
                key: key.cloned(),
                pos,
                snap,
            },
        );
        true
    }

    pub(crate) fn take_pending(&mut self) -> Vec<(Box<str>, PendingScroll)> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        if self.pending.len() == 1 {
            self.order.clear();
            return self.pending.drain().collect();
        }
        let mut out = Vec::with_capacity(self.order.len().min(self.pending.len()));
        for path in self.order.drain(..) {
            if let Some(item) = self.pending.remove(&path) {
                out.push((path, item));
            }
        }
        self.pending.clear();
        out
    }

    pub(crate) fn record_last(&mut self, path: Box<str>, snap: ScrollSnapshot) {
        self.seq = self.seq.wrapping_add(1);
        if let Some(entry) = self.last.get_mut(&path) {
            *entry = (snap, self.seq);
            return;
        }
        if self.last.len() >= TRACK_CAP
            && let Some(oldest) = self
                .last
                .iter()
                .min_by_key(|(_, (_, s))| *s)
                .map(|(k, _)| k.clone())
        {
            self.last.remove(&oldest);
        }
        self.last.insert(path, (snap, self.seq));
    }

    pub(crate) fn should_scroll_to(&self, track_key: &str, idx: usize) -> bool {
        self.last_scroll_to.get(track_key).copied() != Some(idx)
    }

    pub(crate) fn has_scroll_to(&self, track_key: &str) -> bool {
        self.last_scroll_to.contains_key(track_key)
            || self.pending_scroll_to.iter().any(|p| p.track_key == track_key)
    }

    pub(crate) fn alloc_scroll_to_id(&mut self) -> u64 {
        self.scroll_to_seq = self.scroll_to_seq.wrapping_add(1);
        self.scroll_to_seq
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn queue_scroll_to(
        &mut self,
        id: u64,
        surface: Rc<str>,
        track_key: String,
        list_key: String,
        row_key: String,
        idx: usize,
        inline: bool,
    ) {
        // A list scrolled again updates its index in place; only a new list clones its track key.
        if let Some(last) = self.last_scroll_to.get_mut(track_key.as_str()) {
            *last = idx;
        } else {
            if self.last_scroll_to.len() >= SCROLL_TO_CAP
                && let Some(first) = self.last_scroll_to.keys().next().cloned()
            {
                self.last_scroll_to.remove(&first);
            }
            self.last_scroll_to.insert(track_key.clone(), idx);
        }
        self.pending_scroll_to.retain(|p| p.track_key != track_key);
        self.pending_scroll_to.push(PendingScrollTo {
            id,
            surface,
            track_key,
            list_key,
            row_key,
            inline,
        });
    }

    pub(crate) fn rekey_scroll_to(&mut self, id: u64, new_key: &str) {
        if let Some(target) = self.pending_scroll_to.iter_mut().find(|p| p.id == id) {
            target.list_key.clear();
            target.list_key.push_str(new_key);
        }
    }

    pub(crate) fn clear_scroll_to(&mut self, track_key: &str) {
        if self.last_scroll_to.is_empty() && self.pending_scroll_to.is_empty() {
            return;
        }
        self.last_scroll_to.remove(track_key);
        self.pending_scroll_to.retain(|p| p.track_key != track_key);
    }

    pub(crate) fn take_scroll_to(&mut self) -> Vec<PendingScrollTo> {
        std::mem::take(&mut self.pending_scroll_to)
    }

    pub(crate) fn take_scroll_to_for(&mut self, surfaces: Option<&[&str]>) -> Vec<PendingScrollTo> {
        let Some(allowed) = surfaces else {
            return self.take_scroll_to();
        };
        if allowed.is_empty() || self.pending_scroll_to.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.pending_scroll_to.len() {
            if allowed.iter().any(|&s| s == self.pending_scroll_to[i].surface.as_ref()) {
                out.push(self.pending_scroll_to.remove(i));
            } else {
                i += 1;
            }
        }
        out
    }

    pub(crate) fn take_pending_for(
        &mut self,
        surfaces: Option<&[&str]>,
    ) -> Vec<(Box<str>, PendingScroll)> {
        let Some(allowed) = surfaces else {
            return self.take_pending();
        };
        if allowed.is_empty() || self.pending.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut kept = VecDeque::with_capacity(self.order.len());
        while let Some(path) = self.order.pop_front() {
            let matches = self
                .pending
                .get(&path)
                .is_some_and(|item| allowed.iter().any(|&s| s == item.cb.surface.as_ref()));
            if matches {
                if let Some(item) = self.pending.remove(&path) {
                    out.push((path, item));
                }
            } else if self.pending.contains_key(&path) {
                kept.push_back(path);
            }
        }
        self.order = kept;
        out
    }

    /// Records the script version seen by each surface in `surfaces`, returning `true` if any
    /// previously polled surface saw a newer version (for example, after a sibling overlay ran a
    /// timer or async completion).
    pub(crate) fn note_seen_version(&mut self, surfaces: &[&str], version: u64) -> bool {
        let mut changed = false;
        for &name in surfaces {
            if let Some(prev) = self.seen_versions.get_mut(name) {
                if *prev != version {
                    *prev = version;
                    changed = true;
                }
            } else {
                if self.seen_versions.len() >= SCROLL_TO_CAP
                    && let Some(first) = self.seen_versions.keys().next().cloned()
                {
                    self.seen_versions.remove(&first);
                }
                self.seen_versions.insert(name.into(), version);
            }
        }
        changed
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn last_len(&self) -> usize {
        self.last.len()
    }

    #[cfg(test)]
    #[cfg(feature = "compiler")]
    pub(crate) fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "scroll_tests.rs"]
mod tests;

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "scroll_wrap_tests.rs"]
mod wrap_tests;
