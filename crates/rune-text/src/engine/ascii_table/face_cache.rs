//! Per-`Shaper` cache of variation-invariant `GSUB` and `GPOS` audit results for
//! [`super::AsciiShapeTable`].
//!
//! [`super::audit::audit_gsub_lookups`] and [`super::audit::audit_gpos_lookups`] reject tables
//! with `FeatureVariations` or active `rvrn`/`trak` lookups, so resolved active lookup lists and
//! contextual rules do not depend on normalized variation coordinates (`wght`, `opsz`, ...), and
//! GSUB-only feature toggles (such as `liga=0`/`clig=0` when `letter_spacing != 0`) leave the
//! resolved `GPOS` lookup list unchanged. Caching post-`GSUB` snapshots and compact `GPOS`
//! pair-kerning step templates keyed by `(blob_id, face_index, active_lookups, slot_gid, eligible)`
//! avoids re-scanning the same OpenType tables across weights and feature subsets while keeping
//! replayed tables 0-ULP identical to an uncached audit.

#![forbid(unsafe_code)]

use rune_font::GlyphId;

use super::audit::{AuditState, GposVar};
use super::context::{ContextRule, MAX_CONTEXT_RULES, push_or_merge_rule};
use super::index::SlotReach;
use super::punct::PunctAuditCache;
use super::{ASCII_BIT_LUT, ASCII_COUNT, TOTAL_SLOTS, slot_to_byte};

pub(super) const MAX_ENTRIES: usize = 32;
const NO_VAR: u16 = u16::MAX;

#[inline]
pub(super) fn fnv_mix(mut h: u64, v: u64) -> u64 {
    h ^= v;
    h.wrapping_mul(0x0000_0100_0000_01b3)
}

fn hash_audit_key(
    blob_id: u64,
    face_index: u32,
    eligible: u128,
    slot_gid: &[GlyphId; TOTAL_SLOTS],
    active: &[u16],
    extra: u8,
) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    h = fnv_mix(h, blob_id);
    h = fnv_mix(h, (u64::from(face_index) << 8) | u64::from(extra));
    h = fnv_mix(h, eligible as u64);
    h = fnv_mix(h, (eligible >> 64) as u64);
    h = fnv_mix(h, active.len() as u64);
    for &idx in active {
        h = fnv_mix(h, u64::from(idx));
    }
    for &g in slot_gid {
        h = fnv_mix(h, u64::from(g.0));
    }
    h
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PairStep {
    pub(super) s1: u8,
    pub(super) s2: u8,
    pub(super) x_adv: i16,
    pub(super) outer: u16,
    pub(super) inner: u16,
}

impl PairStep {
    #[inline]
    pub(super) fn new(s1: usize, s2: usize, x_adv: i16, var_idx: Option<(u16, u16)>) -> Self {
        let (outer, inner) = var_idx.unwrap_or((NO_VAR, NO_VAR));
        Self { s1: s1 as u8, s2: s2 as u8, x_adv, outer, inner }
    }

    #[inline]
    pub(super) fn var_index(self) -> Option<(u16, u16)> {
        (self.outer != NO_VAR || self.inner != NO_VAR).then_some((self.outer, self.inner))
    }
}

#[inline]
pub(super) fn resolve_step_delta(
    p: PairStep,
    var: GposVar<'_>,
    ivs_cache: &mut [(u64, f32); 256],
) -> Option<f32> {
    let Some((outer, inner)) = p.var_index() else {
        return Some(0.0);
    };
    let key = (u64::from(outer) << 16) | u64::from(inner);
    let h = (usize::from(outer).wrapping_mul(31) ^ usize::from(inner)) & 255;
    if ivs_cache[h].0 == key {
        return Some(ivs_cache[h].1);
    }
    let d = var.compute_delta(outer, inner)?;
    if !d.is_finite() {
        return None;
    }
    ivs_cache[h] = (key, d);
    Some(d)
}

pub(super) struct PairRecorder {
    pub(super) steps: Vec<PairStep>,
    pub(super) cacheable: bool,
}

impl PairRecorder {
    #[inline]
    pub(super) fn new() -> Self {
        Self { steps: Vec::new(), cacheable: true }
    }

    #[inline]
    pub(super) fn record(&mut self, s1: usize, s2: usize, x_adv: i16, var_idx: Option<(u16, u16)>) {
        self.record_bounded(s1, s2, ASCII_COUNT, x_adv, var_idx);
    }

    #[inline]
    pub(super) fn record_bounded(
        &mut self,
        s1: usize,
        s2: usize,
        max_slot: usize,
        x_adv: i16,
        var_idx: Option<(u16, u16)>,
    ) {
        if !self.cacheable || (x_adv == 0 && var_idx.is_none()) {
            return;
        }
        let limit = max_slot.min(usize::from(u8::MAX) + 1);
        if s1 >= limit || s2 >= limit || var_idx == Some((NO_VAR, NO_VAR)) {
            self.cacheable = false;
            return;
        }
        self.steps.push(PairStep::new(s1, s2, x_adv, var_idx));
    }
}

struct GsubKey {
    hash: u64,
    blob_id: u64,
    face_index: u32,
    init_eligible: u128,
    slot_gid: [GlyphId; TOTAL_SLOTS],
    active: Box<[u16]>,
}

impl GsubKey {
    #[inline]
    fn matches(
        &self,
        hash: u64,
        blob_id: u64,
        face_index: u32,
        init_eligible: u128,
        slot_gid: &[GlyphId; TOTAL_SLOTS],
        active: &[u16],
    ) -> bool {
        self.hash == hash
            && self.blob_id == blob_id
            && self.face_index == face_index
            && self.init_eligible == init_eligible
            && &*self.active == active
            && &self.slot_gid == slot_gid
    }

    fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.active)
    }
}

struct GsubSnapshot {
    eligible: u128,
    ctx_unsafe: u128,
    edge_unsafe: u128,
    fallback_next_mask: [u128; ASCII_COUNT],
    context_rules: Box<[ContextRule]>,
    ignore_rules: Box<[ContextRule]>,
    ignore_anchor_unsafe: u128,
    ignore_neighbor_unsafe: u128,
    any_skip_non_marks: bool,
    nested_unsafe: bool,
    max_back: u8,
    max_look: u8,
    max_input_tail: u8,
    gsub_nested: Box<[u16]>,
    reachable_offsets: [u32; TOTAL_SLOTS + 1],
    reachable_gids: Box<[GlyphId]>,
}

impl GsubSnapshot {
    fn capture(st: &AuditState, reachable: &[SlotReach]) -> Self {
        let total: usize = reachable.iter().map(SlotReach::len).sum();
        let mut offsets = [0_u32; TOTAL_SLOTS + 1];
        let mut gids = Vec::with_capacity(total);
        for (slot, list) in reachable.iter().enumerate().take(TOTAL_SLOTS) {
            offsets[slot] = gids.len() as u32;
            gids.extend_from_slice(list);
        }
        offsets[TOTAL_SLOTS] = gids.len() as u32;
        Self {
            eligible: st.eligible,
            ctx_unsafe: st.ctx_unsafe,
            edge_unsafe: st.edge_unsafe,
            fallback_next_mask: st.fallback_next_mask,
            context_rules: st.context_rules.as_slice().into(),
            ignore_rules: st.ignore_rules.as_slice().into(),
            ignore_anchor_unsafe: st.ignore_anchor_unsafe,
            ignore_neighbor_unsafe: st.ignore_neighbor_unsafe,
            any_skip_non_marks: st.any_skip_non_marks,
            nested_unsafe: st.nested_unsafe,
            max_back: st.max_back,
            max_look: st.max_look,
            max_input_tail: st.max_input_tail,
            gsub_nested: st.gsub_nested.as_slice().into(),
            reachable_offsets: offsets,
            reachable_gids: gids.into_boxed_slice(),
        }
    }

    fn apply_into(&self, active: Vec<u16>, st: &mut AuditState, reachable: &mut [SlotReach]) {
        st.eligible = self.eligible;
        st.ctx_unsafe = self.ctx_unsafe;
        st.edge_unsafe = self.edge_unsafe;
        st.fallback_next_mask = self.fallback_next_mask;
        st.context_rules.clear();
        st.context_rules.extend_from_slice(&self.context_rules);
        st.ignore_rules.clear();
        st.ignore_rules.extend_from_slice(&self.ignore_rules);
        st.ignore_anchor_unsafe = self.ignore_anchor_unsafe;
        st.ignore_neighbor_unsafe = self.ignore_neighbor_unsafe;
        st.any_skip_non_marks = self.any_skip_non_marks;
        st.nested_unsafe = self.nested_unsafe;
        st.max_back = self.max_back;
        st.max_look = self.max_look;
        st.max_input_tail = self.max_input_tail;
        st.gsub_active = active;
        st.gsub_nested.clear();
        st.gsub_nested.extend_from_slice(&self.gsub_nested);
        for (slot, dst) in reachable.iter_mut().enumerate().take(TOTAL_SLOTS) {
            let lo = self.reachable_offsets[slot] as usize;
            let hi = self.reachable_offsets[slot + 1] as usize;
            dst.clear();
            dst.extend_from_slice(&self.reachable_gids[lo..hi]);
        }
    }

    fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.context_rules)
            + std::mem::size_of_val(&*self.ignore_rules)
            + std::mem::size_of_val(&*self.gsub_nested)
            + std::mem::size_of_val(&*self.reachable_gids)
    }
}

struct GposKey {
    hash: u64,
    blob_id: u64,
    face_index: u32,
    var_mode: u8,
    in_eligible: u128,
    slot_gid: [GlyphId; TOTAL_SLOTS],
    active: Box<[u16]>,
}

impl GposKey {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn matches(
        &self,
        hash: u64,
        blob_id: u64,
        face_index: u32,
        var_mode: u8,
        in_eligible: u128,
        slot_gid: &[GlyphId; TOTAL_SLOTS],
        active: &[u16],
    ) -> bool {
        self.hash == hash
            && self.blob_id == blob_id
            && self.face_index == face_index
            && self.var_mode == var_mode
            && self.in_eligible == in_eligible
            && &*self.active == active
            && &self.slot_gid == slot_gid
    }

    fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.active)
    }
}

struct GposSnapshot {
    eligible_after_loop: u128,
    var_single_mask: u128,
    ctx_unsafe: u128,
    edge_unsafe: u128,
    fallback_next_mask: [u128; ASCII_COUNT],
    context_rules: Box<[ContextRule]>,
    any_skip_non_marks: bool,
    nested_unsafe: bool,
    max_back: u8,
    max_look: u8,
    max_input_tail: u8,
    has_pairs: bool,
    pair_steps: Box<[PairStep]>,
}

impl GposSnapshot {
    fn replay_into(
        &self,
        var: GposVar<'_>,
        base_x_advance: &[i32; ASCII_COUNT],
        active: Vec<u16>,
        st: &mut AuditState,
    ) -> bool {
        if !self.context_rules.is_empty()
            && st.context_rules.len().saturating_add(self.context_rules.len()) > MAX_CONTEXT_RULES
        {
            return false;
        }
        let mut pair_first_mask = 0_u128;
        let pair_advances = if self.has_pairs {
            let mut advs = Vec::with_capacity(ASCII_COUNT * ASCII_COUNT);
            for &base in base_x_advance {
                advs.resize(advs.len() + ASCII_COUNT, base as f32);
            }
            let mut ivs_cache = [(u64::MAX, 0.0_f32); 256];
            for &p in &*self.pair_steps {
                let Some(vd) = resolve_step_delta(p, var, &mut ivs_cache) else {
                    return false;
                };
                let step = f32::from(p.x_adv) + vd;
                if !step.is_finite() {
                    return false;
                }
                if step != 0.0 {
                    let s1 = usize::from(p.s1);
                    let s2 = usize::from(p.s2);
                    let next = advs[s1 * ASCII_COUNT + s2] + step;
                    if !next.is_finite() {
                        return false;
                    }
                    advs[s1 * ASCII_COUNT + s2] = next;
                    pair_first_mask |= ASCII_BIT_LUT[usize::from(slot_to_byte(s1))];
                }
            }
            Some(advs)
        } else {
            None
        };
        st.eligible = self.eligible_after_loop & !(self.var_single_mask & pair_first_mask);
        st.ctx_unsafe |= self.ctx_unsafe;
        st.edge_unsafe |= self.edge_unsafe;
        for (dst, &src) in st.fallback_next_mask.iter_mut().zip(&self.fallback_next_mask) {
            *dst |= src;
        }
        for &rule in &*self.context_rules {
            let pushed = push_or_merge_rule(&mut st.context_rules, rule);
            debug_assert!(pushed, "pre-checked MAX_CONTEXT_RULES capacity");
        }
        st.any_skip_non_marks |= self.any_skip_non_marks;
        st.nested_unsafe |= self.nested_unsafe;
        st.max_back = st.max_back.max(self.max_back);
        st.max_look = st.max_look.max(self.max_look);
        st.max_input_tail = st.max_input_tail.max(self.max_input_tail);
        st.pair_advances = pair_advances;
        st.pair_dirty_rows = pair_first_mask;
        st.gpos_active = active;
        true
    }

    fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.context_rules) + std::mem::size_of_val(&*self.pair_steps)
    }
}

pub(super) struct ProbeKey {
    hash: u64,
    blob_id: u64,
    face_index: u32,
    words: Box<[u64]>,
}

impl ProbeKey {
    pub(super) fn new(hash: u64, blob_id: u64, face_index: u32, words: &[u64]) -> Self {
        Self { hash, blob_id, face_index, words: words.to_vec().into_boxed_slice() }
    }

    pub(super) fn hash_of(blob_id: u64, face_index: u32, words: &[u64]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        h = fnv_mix(h, blob_id);
        h = fnv_mix(h, u64::from(face_index));
        h = fnv_mix(h, words.len() as u64);
        for &w in words {
            h = fnv_mix(h, w);
        }
        h
    }

    pub(super) fn matches(&self, hash: u64, blob_id: u64, face_index: u32, words: &[u64]) -> bool {
        self.hash == hash && self.blob_id == blob_id && self.face_index == face_index && &*self.words == words
    }

    pub(super) fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.words)
    }
}

#[derive(Clone, Copy)]
pub(super) struct ProbeSnapshot {
    pub init_eligible: u128,
    pub reprobe_mask: u128,
    pub cmap_gids: [GlyphId; ASCII_COUNT],
    pub slot_gid: [GlyphId; TOTAL_SLOTS],
    pub glyph_id: [u16; ASCII_COUNT],
}

/// Bounded per-`Shaper` MRU cache of variation-invariant `GSUB`/`GPOS` audit results and
/// single-glyph ASCII probe snapshots.
pub(crate) struct FaceAuditCache {
    gsub: Vec<(GsubKey, Option<GsubSnapshot>)>,
    gpos: Vec<(GposKey, Option<GposSnapshot>)>,
    probes: Vec<(ProbeKey, ProbeSnapshot)>,
    punct: PunctAuditCache,
    pub(super) probe_scratch: Vec<u64>,
    dirty: bool,
    #[cfg(test)]
    pub(crate) gsub_hits: usize,
    #[cfg(test)]
    pub(crate) gpos_hits: usize,
    #[cfg(test)]
    pub(crate) probe_hits: usize,
}

impl Default for FaceAuditCache {
    fn default() -> Self {
        Self::new()
    }
}

impl FaceAuditCache {
    pub(crate) fn new() -> Self {
        Self {
            gsub: Vec::new(),
            gpos: Vec::new(),
            probes: Vec::new(),
            punct: PunctAuditCache::new(),
            probe_scratch: Vec::new(),
            dirty: false,
            #[cfg(test)]
            gsub_hits: 0,
            #[cfg(test)]
            gpos_hits: 0,
            #[cfg(test)]
            probe_hits: 0,
        }
    }

    pub(crate) fn clear(&mut self) {
        let mut cleared = self.punct.clear();
        if !self.gsub.is_empty()
            || !self.gpos.is_empty()
            || !self.probes.is_empty()
            || !self.probe_scratch.is_empty()
            || self.gsub.capacity() > 0
            || self.gpos.capacity() > 0
            || self.probes.capacity() > 0
            || self.probe_scratch.capacity() > 0
        {
            self.gsub.clear();
            self.gsub.shrink_to_fit();
            self.gpos.clear();
            self.gpos.shrink_to_fit();
            self.probes.clear();
            self.probes.shrink_to_fit();
            self.probe_scratch.clear();
            self.probe_scratch.shrink_to_fit();
            cleared = true;
        }
        if cleared {
            self.dirty = true;
        }
    }

    #[inline]
    pub(super) fn punct_mut(&mut self) -> (&mut PunctAuditCache, &mut bool) {
        (&mut self.punct, &mut self.dirty)
    }

    #[cfg(test)]
    pub(crate) fn punct_probe_hits(&self) -> usize {
        self.punct.probe_hits
    }

    #[cfg(test)]
    pub(crate) fn punct_gsub_hits(&self) -> usize {
        self.punct.gsub_hits
    }

    #[cfg(test)]
    pub(crate) fn punct_gpos_hits(&self) -> usize {
        self.punct.gpos_hits
    }

    #[inline]
    pub(crate) fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        let gsub_b: usize = self.gsub.capacity()
            * std::mem::size_of::<(GsubKey, Option<GsubSnapshot>)>()
            + self
                .gsub
                .iter()
                .map(|(k, v)| k.heap_bytes() + v.as_ref().map_or(0, GsubSnapshot::heap_bytes))
                .sum::<usize>();
        let gpos_b: usize = self.gpos.capacity()
            * std::mem::size_of::<(GposKey, Option<GposSnapshot>)>()
            + self
                .gpos
                .iter()
                .map(|(k, v)| k.heap_bytes() + v.as_ref().map_or(0, GposSnapshot::heap_bytes))
                .sum::<usize>();
        let probes_b: usize = self.probes.capacity()
            * std::mem::size_of::<(ProbeKey, ProbeSnapshot)>()
            + self.probes.iter().map(|(k, _)| k.heap_bytes()).sum::<usize>()
            + self.probe_scratch.capacity() * std::mem::size_of::<u64>();
        gsub_b + gpos_b + probes_b + self.punct.heap_bytes()
    }

    pub(super) fn get_probe(&mut self, blob_id: u64, face_index: u32, words: &[u64]) -> Option<ProbeSnapshot> {
        let hash = ProbeKey::hash_of(blob_id, face_index, words);
        let pos = self.probes.iter().position(|(k, _)| k.matches(hash, blob_id, face_index, words))?;
        if pos > 0 {
            self.probes[..=pos].rotate_right(1);
        }
        #[cfg(test)]
        {
            self.probe_hits += 1;
        }
        Some(self.probes[0].1)
    }

    pub(super) fn insert_probe(&mut self, blob_id: u64, face_index: u32, words: &[u64], snap: ProbeSnapshot) {
        let hash = ProbeKey::hash_of(blob_id, face_index, words);
        if let Some(pos) = self.probes.iter().position(|(k, _)| k.matches(hash, blob_id, face_index, words)) {
            self.probes.remove(pos);
        } else if self.probes.len() >= MAX_ENTRIES {
            self.probes.pop();
        }
        self.probes.insert(0, (ProbeKey::new(hash, blob_id, face_index, words), snap));
        self.dirty = true;
    }

    #[inline]
    pub(super) fn restore_probe_scratch(&mut self, scratch: Vec<u64>, prev_cap: usize) {
        if scratch.capacity() != prev_cap {
            self.dirty = true;
        }
        self.probe_scratch = scratch;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_gsub(
        &mut self,
        blob_id: u64,
        face_index: u32,
        init_eligible: u128,
        slot_gid: &[GlyphId; TOTAL_SLOTS],
        active: &[u16],
        st: &mut AuditState,
        reachable: &mut [SlotReach],
    ) -> Option<bool> {
        let hash = hash_audit_key(blob_id, face_index, init_eligible, slot_gid, active, 0);
        let pos = self.gsub.iter().position(|(k, _)| {
            k.matches(hash, blob_id, face_index, init_eligible, slot_gid, active)
        })?;
        if pos > 0 {
            self.gsub[..=pos].rotate_right(1);
        }
        #[cfg(test)]
        {
            self.gsub_hits += 1;
        }
        match &self.gsub[0].1 {
            Some(snap) => {
                snap.apply_into(active.to_vec(), st, reachable);
                Some(true)
            }
            None => Some(false),
        }
    }

    pub(super) fn insert_gsub(
        &mut self,
        blob_id: u64,
        face_index: u32,
        init_eligible: u128,
        slot_gid: [GlyphId; TOTAL_SLOTS],
        active: &[u16],
        ok: Option<(&AuditState, &[SlotReach])>,
    ) {
        let hash = hash_audit_key(blob_id, face_index, init_eligible, &slot_gid, active, 0);
        if let Some(pos) = self.gsub.iter().position(|(k, _)| {
            k.matches(hash, blob_id, face_index, init_eligible, &slot_gid, active)
        }) {
            self.gsub.remove(pos);
        } else if self.gsub.len() >= MAX_ENTRIES {
            self.gsub.pop();
        }
        let key =
            GsubKey { hash, blob_id, face_index, init_eligible, slot_gid, active: active.into() };
        let val = ok.map(|(st, r)| GsubSnapshot::capture(st, r));
        self.gsub.insert(0, (key, val));
        self.dirty = true;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_gpos(
        &mut self,
        blob_id: u64,
        face_index: u32,
        var_mode: u8,
        in_eligible: u128,
        slot_gid: &[GlyphId; TOTAL_SLOTS],
        active: &[u16],
        var: GposVar<'_>,
        base_x_advance: &[i32; ASCII_COUNT],
        st: &mut AuditState,
    ) -> Option<bool> {
        let hash = hash_audit_key(blob_id, face_index, in_eligible, slot_gid, active, var_mode);
        let pos = self.gpos.iter().position(|(k, _)| {
            k.matches(hash, blob_id, face_index, var_mode, in_eligible, slot_gid, active)
        })?;
        if pos > 0 {
            self.gpos[..=pos].rotate_right(1);
        }
        match &self.gpos[0].1 {
            Some(snap) => {
                if snap.replay_into(var, base_x_advance, active.to_vec(), st) {
                    #[cfg(test)]
                    {
                        self.gpos_hits += 1;
                    }
                    Some(true)
                } else {
                    None
                }
            }
            None => {
                #[cfg(test)]
                {
                    self.gpos_hits += 1;
                }
                Some(false)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert_gpos(
        &mut self,
        blob_id: u64,
        face_index: u32,
        var_mode: u8,
        in_eligible: u128,
        slot_gid: [GlyphId; TOTAL_SLOTS],
        active: &[u16],
        val: Option<(&AuditState, u128, u128, Vec<PairStep>)>,
    ) {
        let hash = hash_audit_key(blob_id, face_index, in_eligible, &slot_gid, active, var_mode);
        if let Some(pos) = self.gpos.iter().position(|(k, _)| {
            k.matches(hash, blob_id, face_index, var_mode, in_eligible, &slot_gid, active)
        }) {
            self.gpos.remove(pos);
        } else if self.gpos.len() >= MAX_ENTRIES {
            self.gpos.pop();
        }
        let key = GposKey {
            hash,
            blob_id,
            face_index,
            var_mode,
            in_eligible,
            slot_gid,
            active: active.into(),
        };
        let snap = val.map(|(st, eligible_after_loop, var_single_mask, steps)| GposSnapshot {
            eligible_after_loop,
            var_single_mask,
            ctx_unsafe: st.ctx_unsafe,
            edge_unsafe: st.edge_unsafe,
            fallback_next_mask: st.fallback_next_mask,
            context_rules: st.context_rules.as_slice().into(),
            any_skip_non_marks: st.any_skip_non_marks,
            nested_unsafe: st.nested_unsafe,
            max_back: st.max_back,
            max_look: st.max_look,
            max_input_tail: st.max_input_tail,
            has_pairs: st.pair_advances.is_some(),
            pair_steps: steps.into_boxed_slice(),
        });
        self.gpos.insert(0, (key, snap));
        self.dirty = true;
    }
}
