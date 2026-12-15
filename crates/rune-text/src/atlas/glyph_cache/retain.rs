//! [`GlyphCache`] retention: per-frame LRU eviction, soft and idle-rest trims, and marking
//! visible layouts' entries used so a trim keeps them.
use std::collections::VecDeque;

use super::{
    ACTIVE_SOFT_BYTES, Entry, GlyphCache, IDLE_BYTES, IDLE_ENTRIES, Key, MAX_BYTES, MAX_ENTRIES,
    MOUNTED_COLD_FRAMES, SOFT_TRIM_STALE_FRAMES, retire_with_ring,
};
use crate::*;

impl GlyphCache {
    /// During soft trims (`idle_rest == false`), drops orphaned entries, the spare buffer, and
    /// offscreen entries unpainted for `>= MOUNTED_COLD_FRAMES` frames, shrinks per-entry buffers,
    /// and evicts `> SOFT_TRIM_STALE_FRAMES` LRU entries down to `ACTIVE_SOFT_BYTES`; at idle
    /// rest (`idle_rest == true`), keeps only latest-frame entries within `IDLE_BYTES` /
    /// `IDLE_ENTRIES`.
    pub(crate) fn trim(&mut self, idle_rest: bool) {
        self.trim_with(idle_rest, |_| false);
    }

    /// Like [`Self::trim`], additionally evicting during soft trims (`idle_rest == false`) any
    /// entry older than `SOFT_TRIM_STALE_FRAMES` frames whose `Rc<Layout>` is held solely by
    /// `TextSystem`'s layout cache (`strong_count() == 1 && is_cache_only(layout_ptr)`), any
    /// offscreen entry unpainted for at least `MOUNTED_COLD_FRAMES` frames even when `refs > 1`,
    /// and (if bytes still exceed `ACTIVE_SOFT_BYTES`) LRU entries older than
    /// `SOFT_TRIM_STALE_FRAMES` down to `ACTIVE_SOFT_BYTES`.
    pub(crate) fn trim_with(&mut self, idle_rest: bool, mut is_cache_only: impl FnMut(usize) -> bool) {
        self.spare = None;
        self.spare_frame = 0;
        self.spare_ring = VecDeque::new();
        self.spare_ring_bytes = 0;
        crate::paragraphs::clear_paragraph_vec_pool();
        crate::paragraphs::clear_paragraph_scratch();
        let frame = self.frame;
        self.entries.retain(|k, e| {
            let refs = e.layout.strong_count();
            if refs == 0 {
                return false;
            }
            if idle_rest {
                e.used == frame
            } else {
                let age = frame.saturating_sub(e.used);
                age < MOUNTED_COLD_FRAMES
                    && (refs > 1 || age <= SOFT_TRIM_STALE_FRAMES || !is_cache_only(k.layout))
            }
        });
        let mut bytes = 0usize;
        for e in self.entries.values_mut() {
            e.shrink_to_fit();
            bytes += e.size();
        }
        self.bytes = bytes;
        if !idle_rest {
            if self.bytes > ACTIVE_SOFT_BYTES {
                self.evict_lru_to(ACTIVE_SOFT_BYTES, usize::MAX, |e| {
                    frame.saturating_sub(e.used) > SOFT_TRIM_STALE_FRAMES
                });
            }
            let cap = self
                .entries
                .len()
                .saturating_add(self.entries.len() >> 2)
                .max(64);
            if self.entries.capacity() > crate::hash_usable_cap(cap) {
                self.entries.shrink_to(cap);
            }
            self.sync_gauge();
            return;
        }
        if self.bytes > IDLE_BYTES || self.entries.len() > IDLE_ENTRIES {
            self.evict_lru_to(IDLE_BYTES, IDLE_ENTRIES, |_| true);
        }
        if self.entries.is_empty() {
            self.entries = Default::default();
            self.touch_single = Default::default();
            self.touch_para_groups = Default::default();
            self.touch_newest = Vec::new();
            self.touch_single_len = 0;
            self.touch_para_groups_len = 0;
            self.touch_newest_len = 0;
        } else {
            let cap = self.entries.len().max(16);
            let target = cap.saturating_add(cap >> 2);
            if self.entries.capacity() > crate::hash_usable_cap(target) {
                self.entries.shrink_to(target);
            }
            let single_cap = self.touch_single_len.max(64);
            self.touch_single.clear();
            if self.touch_single.capacity() > crate::hash_usable_cap(single_cap) {
                self.touch_single.shrink_to(single_cap);
            }
            let para_cap = self.touch_para_groups_len.max(64);
            self.touch_para_groups.clear();
            if self.touch_para_groups.capacity() > crate::hash_usable_cap(para_cap) {
                self.touch_para_groups.shrink_to(para_cap);
            }
            let newest_cap = self.touch_newest_len.max(64);
            self.touch_newest.clear();
            if self.touch_newest.capacity() > newest_cap {
                self.touch_newest.shrink_to(newest_cap);
            }
        }
        self.sync_gauge();
    }

    fn evict_lru_to(&mut self, max_bytes: usize, max_entries: usize, eligible: impl Fn(&Entry) -> bool) {
        let mut order: Vec<(u64, usize, Key)> = self
            .entries
            .iter()
            .filter(|(_, e)| eligible(e))
            .map(|(&k, e)| (e.used, e.size(), k))
            .collect();
        order.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.layout.cmp(&b.2.layout))
                .then_with(|| a.2.inks.cmp(&b.2.inks))
                .then_with(|| a.2.apple.cmp(&b.2.apple))
        });
        for (_, _, key) in order {
            if self.bytes <= max_bytes && self.entries.len() <= max_entries {
                break;
            }
            if let Some(e) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(e.size());
            }
        }
    }

    /// Drops entries whose layout is gone, then the least recently painted while over budget.
    pub(crate) fn begin_frame(&mut self) {
        self.frame += 1;
        let frame = self.frame;
        if self.spare_frame < frame {
            self.spare = None;
        }
        let mut expired_any = false;
        while self
            .spare_ring
            .front()
            .is_some_and(|s| s.valid_frame < frame)
        {
            if let Some(old) = self.spare_ring.pop_front() {
                self.spare_ring_bytes = self.spare_ring_bytes.saturating_sub(old.entry.size());
                expired_any = true;
            }
        }
        if expired_any && self.spare_ring.is_empty() {
            self.spare_ring.shrink_to_fit();
        }
        let before = self.entries.len();
        for (_, e) in self.entries.extract_if(|_, e| e.layout.strong_count() == 0) {
            retire_with_ring(
                &mut self.spare,
                &mut self.spare_frame,
                &mut self.spare_ring,
                &mut self.spare_ring_bytes,
                e,
                frame,
            );
        }
        if self.entries.len() != before {
            self.bytes = self.entries.values().map(Entry::size).sum();
        }
        if self.bytes > MAX_BYTES || self.entries.len() > MAX_ENTRIES {
            let mut order: Vec<(u64, Key)> = self.entries.iter().map(|(k, e)| (e.used, *k)).collect();
            order.sort_unstable_by_key(|e| e.0);
            for (_, key) in order {
                if self.bytes <= MAX_BYTES * 3 / 4 && self.entries.len() <= MAX_ENTRIES * 3 / 4 {
                    break;
                }
                if let Some(e) = self.entries.remove(&key) {
                    self.bytes -= e.size();
                    retire_with_ring(
                        &mut self.spare,
                        &mut self.spare_frame,
                        &mut self.spare_ring,
                        &mut self.spare_ring_bytes,
                        e,
                        frame,
                    );
                }
            }
        }
        self.sync_gauge();
    }

    /// Marks cached entries belonging to any visible `TextLayout` in `layouts` as used on the
    /// current frame so an upcoming `TextSystem::rest()` preserves visible layouts even when the
    /// latest frame served them from `PaintKeep` or `TextQuads` without querying `GlyphCache`.
    /// For multi-paragraph `TextLayout::Paragraphs`, only paragraphs matching that layout's newest
    /// cached frame are touched so scrolled-off paragraphs still evict.
    pub(crate) fn touch_text_layouts<'a>(&mut self, layouts: impl Iterator<Item = &'a TextLayout>) {
        if self.entries.is_empty() {
            self.touch_single_len = 0;
            self.touch_para_groups_len = 0;
            self.touch_newest_len = 0;
            return;
        }
        let single = &mut self.touch_single;
        let para_groups = &mut self.touch_para_groups;
        let newest = &mut self.touch_newest;
        single.clear();
        para_groups.clear();
        newest.clear();
        let mut group_count = 0u32;
        for tl in layouts {
            match tl {
                TextLayout::Single(l) => {
                    if Rc::weak_count(l) > 0 {
                        single.insert(Rc::as_ptr(l).addr());
                    }
                }
                TextLayout::Columns(c) => {
                    if Rc::weak_count(&c.layout) > 0 {
                        single.insert(Rc::as_ptr(&c.layout).addr());
                    }
                }
                TextLayout::Paragraphs(p) => {
                    let g = group_count;
                    let mut any = false;
                    for q in p.paragraphs.iter() {
                        if Rc::weak_count(&q.layout) > 0 {
                            para_groups.insert(Rc::as_ptr(&q.layout).addr(), g);
                            any = true;
                        }
                    }
                    if any {
                        group_count += 1;
                    }
                }
                TextLayout::Custom(_) => {}
            }
        }
        let single_len = single.len();
        let para_len = para_groups.len();
        let newest_len = if para_len == 0 { 0 } else { group_count as usize };
        if single_len == 0 && para_len == 0 {
            self.touch_single_len = 0;
            self.touch_para_groups_len = 0;
            self.touch_newest_len = 0;
            return;
        }
        let frame = self.frame;
        if para_len == 0 {
            for (k, e) in &mut self.entries {
                if single.contains(&k.layout) {
                    e.used = frame;
                }
            }
            single.clear();
            self.touch_single_len = single_len;
            self.touch_para_groups_len = 0;
            self.touch_newest_len = 0;
            self.sync_gauge();
            return;
        }
        newest.resize(newest_len, 0);
        for (k, e) in &self.entries {
            if let Some(&g) = para_groups.get(&k.layout) {
                let slot = &mut newest[g as usize];
                *slot = (*slot).max(e.used);
            }
        }
        for (k, e) in &mut self.entries {
            if single.contains(&k.layout)
                || para_groups.get(&k.layout).is_some_and(|&g| e.used == newest[g as usize])
            {
                e.used = frame;
            }
        }
        single.clear();
        para_groups.clear();
        newest.clear();
        self.touch_single_len = single_len;
        self.touch_para_groups_len = para_len;
        self.touch_newest_len = newest_len;
        self.sync_gauge();
    }
}
