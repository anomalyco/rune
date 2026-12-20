//! Bounded per-`Shaper` MRU cache of variation-invariant UI-punctuation probe snapshots and
//! `GSUB`/`GPOS` audit results, owned by [`super::super::face_cache::FaceAuditCache`].

#![forbid(unsafe_code)]

use rune_font::audit::{Gpos, Gsub};
use rune_font::{
    BufferClusterLevel, Direction, Feature, FontRef, GlyphId, Language, ShapeOptions, ShapePlan,
    Shaper, UnicodeBuffer, tags,
};

use super::audit::{ALL_SLOTS, PunctAudit, audit_gsub_punct};
use super::gpos::{PairState, audit_gpos_punct, ctrl_pair_bits};
use super::super::audit::{GposVar, collect_plan_probe_key, probe_gpos_reprobe_mask};
use super::super::context::{ContextRule, MAX_CONTEXT_RULES, push_or_merge_rule};
use super::super::face_cache::{
    FaceAuditCache, MAX_ENTRIES, PairRecorder, PairStep, ProbeKey, fnv_mix, resolve_step_delta,
};
use super::super::{ASCII_COUNT, ASCII_START, TOTAL_SLOTS, direct_advance, gpos_var_mode, has_byte};
use super::{
    AsciiAuditView, AsciiReach, PUNCT_ALL_MASK, PUNCT_CHARS, PUNCT_COUNT, PUNCT_VIRTUAL_MASK,
    punct_tok, scan_punct_bits,
};

const _: () = assert!(ALL_SLOTS <= (u8::MAX as usize) + 1);
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

#[derive(Clone, Copy)]
struct PunctProbeSnapshot {
    init_eligible: u16,
    reprobe_mask: u16,
    cmap_gids: [GlyphId; PUNCT_COUNT],
    punct_gid: [GlyphId; PUNCT_COUNT],
}

pub(super) struct PunctProbe {
    pub glyph_id: [u16; PUNCT_COUNT],
    pub base_x_advance: [i32; PUNCT_COUNT],
    pub cmap_gids: [GlyphId; PUNCT_COUNT],
    pub punct_gid: [GlyphId; PUNCT_COUNT],
    pub punct_eligible: u16,
}

#[derive(Clone, Copy)]
struct PunctGsubKeyRef<'a> {
    blob_id: u64,
    face_index: u32,
    ascii_eligible: u128,
    punct_eligible: u16,
    cmap_gids: &'a [GlyphId; PUNCT_COUNT],
    punct_gid: &'a [GlyphId; PUNCT_COUNT],
    ascii_reach: AsciiReach<'a>,
    active: &'a [u16],
}

impl PunctGsubKeyRef<'_> {
    fn hash(&self) -> u64 {
        let mut h = fnv_mix(FNV_OFFSET, self.blob_id);
        h = fnv_mix(h, (u64::from(self.face_index) << 16) | u64::from(self.punct_eligible));
        h = fnv_mix(h, self.ascii_eligible as u64);
        h = fnv_mix(h, (self.ascii_eligible >> 64) as u64);
        h = fnv_mix(h, self.active.len() as u64);
        for &idx in self.active {
            h = fnv_mix(h, u64::from(idx));
        }
        for &g in self.cmap_gids.iter().chain(self.punct_gid) {
            h = fnv_mix(h, u64::from(g.0));
        }
        for slot in 0..TOTAL_SLOTS {
            let slice = self.ascii_reach.slot(slot);
            h = fnv_mix(h, slice.len() as u64);
            for &g in slice {
                h = fnv_mix(h, u64::from(g.0));
            }
        }
        h
    }

    fn into_key(self, hash: u64) -> PunctGsubKey {
        let total: usize = (0..TOTAL_SLOTS).map(|s| self.ascii_reach.slot(s).len()).sum();
        let mut reach_offsets = [0_u32; TOTAL_SLOTS + 1];
        let mut gids = Vec::with_capacity(total);
        for slot in 0..TOTAL_SLOTS {
            reach_offsets[slot] = gids.len() as u32;
            gids.extend_from_slice(self.ascii_reach.slot(slot));
        }
        reach_offsets[TOTAL_SLOTS] = gids.len() as u32;
        PunctGsubKey {
            hash,
            blob_id: self.blob_id,
            face_index: self.face_index,
            punct_eligible: self.punct_eligible,
            ascii_eligible: self.ascii_eligible,
            cmap_gids: *self.cmap_gids,
            punct_gid: *self.punct_gid,
            reach_offsets,
            reach_gids: gids.into_boxed_slice(),
            active: self.active.into(),
        }
    }
}

struct PunctGsubKey {
    hash: u64,
    blob_id: u64,
    face_index: u32,
    punct_eligible: u16,
    ascii_eligible: u128,
    cmap_gids: [GlyphId; PUNCT_COUNT],
    punct_gid: [GlyphId; PUNCT_COUNT],
    reach_offsets: [u32; TOTAL_SLOTS + 1],
    reach_gids: Box<[GlyphId]>,
    active: Box<[u16]>,
}

impl PunctGsubKey {
    #[inline]
    fn matches(&self, hash: u64, k: &PunctGsubKeyRef<'_>) -> bool {
        self.hash == hash
            && self.blob_id == k.blob_id
            && self.face_index == k.face_index
            && self.punct_eligible == k.punct_eligible
            && self.ascii_eligible == k.ascii_eligible
            && &*self.active == k.active
            && &self.cmap_gids == k.cmap_gids
            && &self.punct_gid == k.punct_gid
            && (0..TOTAL_SLOTS).all(|slot| {
                let lo = self.reach_offsets[slot] as usize;
                let hi = self.reach_offsets[slot + 1] as usize;
                &self.reach_gids[lo..hi] == k.ascii_reach.slot(slot)
            })
    }

    fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.reach_gids) + std::mem::size_of_val(&*self.active)
    }
}

struct PunctGsubSnapshot {
    punct_eligible: u16,
    ctx_unsafe: u128,
    edge_unsafe: u128,
    fallback_next_ascii: [u16; ASCII_COUNT],
    fallback_next_punct: [u128; PUNCT_COUNT],
    context_rules: Box<[ContextRule]>,
}

impl PunctGsubSnapshot {
    fn capture(st: &PunctAudit) -> Self {
        Self {
            punct_eligible: st.punct_eligible,
            ctx_unsafe: st.ctx_unsafe,
            edge_unsafe: st.edge_unsafe,
            fallback_next_ascii: st.fallback_next_ascii,
            fallback_next_punct: st.fallback_next_punct,
            context_rules: st.context_rules.as_slice().into(),
        }
    }

    fn apply_into(&self, st: &mut PunctAudit) {
        st.punct_eligible = self.punct_eligible;
        st.ctx_unsafe = self.ctx_unsafe;
        st.edge_unsafe = self.edge_unsafe;
        st.fallback_next_ascii = self.fallback_next_ascii;
        st.fallback_next_punct = self.fallback_next_punct;
        st.context_rules.clear();
        st.context_rules.extend_from_slice(&self.context_rules);
    }

    fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.context_rules)
    }
}

#[derive(Clone, Copy)]
struct PunctGposKeyRef<'a> {
    blob_id: u64,
    face_index: u32,
    var_mode: u8,
    ascii_eligible: u128,
    in_punct_eligible: u16,
    all_gids: &'a [GlyphId; ALL_SLOTS],
    active: &'a [u16],
}

impl PunctGposKeyRef<'_> {
    fn hash(&self) -> u64 {
        let mut h = fnv_mix(FNV_OFFSET, self.blob_id);
        let packed = (u64::from(self.face_index) << 24)
            | (u64::from(self.in_punct_eligible) << 8)
            | u64::from(self.var_mode);
        h = fnv_mix(h, packed);
        h = fnv_mix(h, self.ascii_eligible as u64);
        h = fnv_mix(h, (self.ascii_eligible >> 64) as u64);
        h = fnv_mix(h, self.active.len() as u64);
        for &idx in self.active {
            h = fnv_mix(h, u64::from(idx));
        }
        for &g in self.all_gids {
            h = fnv_mix(h, u64::from(g.0));
        }
        h
    }

    fn into_key(self, hash: u64) -> PunctGposKey {
        PunctGposKey {
            hash,
            blob_id: self.blob_id,
            face_index: self.face_index,
            in_punct_eligible: self.in_punct_eligible,
            var_mode: self.var_mode,
            ascii_eligible: self.ascii_eligible,
            all_gids: *self.all_gids,
            active: self.active.into(),
        }
    }
}

struct PunctGposKey {
    hash: u64,
    blob_id: u64,
    face_index: u32,
    in_punct_eligible: u16,
    var_mode: u8,
    ascii_eligible: u128,
    all_gids: [GlyphId; ALL_SLOTS],
    active: Box<[u16]>,
}

impl PunctGposKey {
    #[inline]
    fn matches(&self, hash: u64, k: &PunctGposKeyRef<'_>) -> bool {
        self.hash == hash
            && self.blob_id == k.blob_id
            && self.face_index == k.face_index
            && self.var_mode == k.var_mode
            && self.in_punct_eligible == k.in_punct_eligible
            && self.ascii_eligible == k.ascii_eligible
            && &*self.active == k.active
            && &self.all_gids == k.all_gids
    }

    fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.active)
    }
}

struct PunctGposSnapshot {
    eligible_after_loop: u16,
    has_pairs: bool,
    var_single_mask: u128,
    ctx_unsafe: u128,
    edge_unsafe: u128,
    fallback_next_ascii: [u16; ASCII_COUNT],
    fallback_next_punct: [u128; PUNCT_COUNT],
    context_rules: Box<[ContextRule]>,
    pair_steps: Box<[PairStep]>,
}

impl PunctGposSnapshot {
    fn replay_into(
        &self,
        var: GposVar<'_>,
        ascii_base: &[i32; ASCII_COUNT],
        punct_base: &[i32; PUNCT_COUNT],
        st: &mut PunctAudit,
    ) -> Option<Option<PairState>> {
        if !self.context_rules.is_empty()
            && st.context_rules.len().saturating_add(self.context_rules.len()) > MAX_CONTEXT_RULES
        {
            return None;
        }
        let pair_state = if self.has_pairs {
            let mut ps = PairState::new(ascii_base, punct_base);
            let mut ivs_cache = [(u64::MAX, 0.0_f32); 256];
            for &p in &*self.pair_steps {
                let step = f32::from(p.x_adv) + resolve_step_delta(p, var, &mut ivs_cache)?;
                if !step.is_finite() {
                    return None;
                }
                if step == 0.0 {
                    continue;
                }
                let (s1, s2) = (usize::from(p.s1), usize::from(p.s2));
                if s1 < ASCII_COUNT {
                    if !(TOTAL_SLOTS..ALL_SLOTS).contains(&s2) {
                        return None;
                    }
                    let p2 = s2 - TOTAL_SLOTS;
                    let next = ps.adv_ap[s1 * PUNCT_COUNT + p2] + step;
                    if !next.is_finite() {
                        return None;
                    }
                    ps.adv_ap[s1 * PUNCT_COUNT + p2] = next;
                    ps.had_pair_ap[s1] |= 1_u16 << p2;
                } else if (TOTAL_SLOTS..ALL_SLOTS).contains(&s1) {
                    let p1 = s1 - TOTAL_SLOTS;
                    if (ASCII_COUNT..TOTAL_SLOTS).contains(&s2) {
                        ps.var_ctrl_punct[p1] |= 1_u8 << (s2 - ASCII_COUNT);
                        continue;
                    }
                    let slot = if s2 < ASCII_COUNT {
                        &mut ps.adv_pa[p1 * ASCII_COUNT + s2]
                    } else if s2 < ALL_SLOTS {
                        &mut ps.adv_pp[p1 * PUNCT_COUNT + (s2 - TOTAL_SLOTS)]
                    } else {
                        return None;
                    };
                    let next = *slot + step;
                    if !next.is_finite() {
                        return None;
                    }
                    *slot = next;
                    ps.pair_first_punct |= 1_u16 << p1;
                } else {
                    return None;
                }
            }
            Some(ps)
        } else {
            None
        };
        let pair_first_punct = pair_state.as_ref().map_or(0, |ps| ps.pair_first_punct);
        st.punct_eligible =
            self.eligible_after_loop & !(pair_first_punct & scan_punct_bits(self.var_single_mask));
        st.ctx_unsafe |= self.ctx_unsafe;
        st.edge_unsafe |= self.edge_unsafe;
        for a in 0..ASCII_COUNT {
            let extra = pair_state.as_ref().map_or(0, |ps| {
                if has_byte(self.var_single_mask, ASCII_START + a as u8) { ps.had_pair_ap[a] } else { 0 }
            });
            st.fallback_next_ascii[a] |= self.fallback_next_ascii[a] | extra;
        }
        for p in 0..PUNCT_COUNT {
            let extra = pair_state.as_ref().map_or(0, |ps| ctrl_pair_bits(ps.var_ctrl_punct[p]));
            st.fallback_next_punct[p] |= self.fallback_next_punct[p] | extra;
        }
        for &rule in &*self.context_rules {
            let pushed = push_or_merge_rule(&mut st.context_rules, rule);
            debug_assert!(pushed, "pre-checked MAX_CONTEXT_RULES capacity");
        }
        Some(pair_state)
    }

    fn heap_bytes(&self) -> usize {
        std::mem::size_of_val(&*self.context_rules) + std::mem::size_of_val(&*self.pair_steps)
    }
}

enum PunctGposHit {
    Ok(Option<PairState>),
    Invalid,
}

#[inline]
fn mru_insert<K, V>(entries: &mut Vec<(K, V)>, pos: Option<usize>, key: K, val: V, dirty: &mut bool) {
    if let Some(pos) = pos {
        entries.remove(pos);
    } else if entries.len() >= MAX_ENTRIES {
        entries.pop();
    }
    entries.insert(0, (key, val));
    *dirty = true;
}

/// Bounded MRU cache for UI-punctuation singleton probes, `GSUB` audits, and `GPOS` pair steps.
pub(in super::super) struct PunctAuditCache {
    probes: Vec<(ProbeKey, PunctProbeSnapshot)>,
    gsub: Vec<(PunctGsubKey, Option<PunctGsubSnapshot>)>,
    gpos: Vec<(PunctGposKey, Option<PunctGposSnapshot>)>,
    #[cfg(test)]
    pub(in super::super) probe_hits: usize,
    #[cfg(test)]
    pub(in super::super) gsub_hits: usize,
    #[cfg(test)]
    pub(in super::super) gpos_hits: usize,
}

impl PunctAuditCache {
    pub(in super::super) fn new() -> Self {
        Self {
            probes: Vec::new(), gsub: Vec::new(), gpos: Vec::new(),
            #[cfg(test)] probe_hits: 0, #[cfg(test)] gsub_hits: 0, #[cfg(test)] gpos_hits: 0,
        }
    }

    pub(in super::super) fn clear(&mut self) -> bool {
        if self.probes.capacity() == 0 && self.gsub.capacity() == 0 && self.gpos.capacity() == 0 {
            return false;
        }
        self.probes.clear(); self.probes.shrink_to_fit();
        self.gsub.clear(); self.gsub.shrink_to_fit();
        self.gpos.clear(); self.gpos.shrink_to_fit();
        true
    }

    pub(in super::super) fn heap_bytes(&self) -> usize {
        let probes_b = self.probes.capacity() * std::mem::size_of::<(ProbeKey, PunctProbeSnapshot)>()
            + self.probes.iter().map(|(k, _)| k.heap_bytes()).sum::<usize>();
        let gsub_b = self.gsub.capacity() * std::mem::size_of::<(PunctGsubKey, Option<PunctGsubSnapshot>)>()
            + self.gsub.iter().map(|(k, v)| k.heap_bytes() + v.as_ref().map_or(0, PunctGsubSnapshot::heap_bytes)).sum::<usize>();
        let gpos_b = self.gpos.capacity() * std::mem::size_of::<(PunctGposKey, Option<PunctGposSnapshot>)>()
            + self.gpos.iter().map(|(k, v)| k.heap_bytes() + v.as_ref().map_or(0, PunctGposSnapshot::heap_bytes)).sum::<usize>();
        probes_b + gsub_b + gpos_b
    }

    fn get_probe(&mut self, blob_id: u64, face_index: u32, words: &[u64]) -> Option<PunctProbeSnapshot> {
        let hash = ProbeKey::hash_of(blob_id, face_index, words);
        let pos = self.probes.iter().position(|(k, _)| k.matches(hash, blob_id, face_index, words))?;
        if pos > 0 {
            self.probes[..=pos].rotate_right(1);
        }
        #[cfg(test)] { self.probe_hits += 1; }
        Some(self.probes[0].1)
    }

    fn insert_probe(&mut self, blob_id: u64, face_index: u32, words: &[u64], snap: PunctProbeSnapshot, dirty: &mut bool) {
        let hash = ProbeKey::hash_of(blob_id, face_index, words);
        let pos = self.probes.iter().position(|(k, _)| k.matches(hash, blob_id, face_index, words));
        mru_insert(&mut self.probes, pos, ProbeKey::new(hash, blob_id, face_index, words), snap, dirty);
    }

    fn apply_gsub(&mut self, key: PunctGsubKeyRef<'_>, st: &mut PunctAudit) -> Option<bool> {
        let hash = key.hash();
        let pos = self.gsub.iter().position(|(k, _)| k.matches(hash, &key))?;
        if pos > 0 {
            self.gsub[..=pos].rotate_right(1);
        }
        #[cfg(test)] { self.gsub_hits += 1; }
        match &self.gsub[0].1 {
            Some(snap) => {
                snap.apply_into(st);
                Some(true)
            }
            None => Some(false),
        }
    }

    fn insert_gsub(&mut self, key: PunctGsubKeyRef<'_>, ok: Option<&PunctAudit>, dirty: &mut bool) {
        let hash = key.hash();
        let pos = self.gsub.iter().position(|(k, _)| k.matches(hash, &key));
        mru_insert(&mut self.gsub, pos, key.into_key(hash), ok.map(PunctGsubSnapshot::capture), dirty);
    }

    fn apply_gpos(
        &mut self,
        key: PunctGposKeyRef<'_>,
        var: GposVar<'_>,
        ascii_base: &[i32; ASCII_COUNT],
        punct_base: &[i32; PUNCT_COUNT],
        st: &mut PunctAudit,
    ) -> Option<PunctGposHit> {
        let hash = key.hash();
        let pos = self.gpos.iter().position(|(k, _)| k.matches(hash, &key))?;
        if pos > 0 {
            self.gpos[..=pos].rotate_right(1);
        }
        match &self.gpos[0].1 {
            Some(snap) => {
                let ps = snap.replay_into(var, ascii_base, punct_base, st)?;
                #[cfg(test)] { self.gpos_hits += 1; }
                Some(PunctGposHit::Ok(ps))
            }
            None => {
                #[cfg(test)] { self.gpos_hits += 1; }
                Some(PunctGposHit::Invalid)
            }
        }
    }

    fn insert_gpos(&mut self, key: PunctGposKeyRef<'_>, snap: Option<PunctGposSnapshot>, dirty: &mut bool) {
        let hash = key.hash();
        let pos = self.gpos.iter().position(|(k, _)| k.matches(hash, &key));
        mru_insert(&mut self.gpos, pos, key.into_key(hash), snap, dirty);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn probe_punct(
    font: &FontRef<'_>,
    font_index: u32,
    harf_shaper: &Shaper<'_>,
    shaper_plan: &ShapePlan,
    language: Option<&Language>,
    features: &[Feature],
    gsub: Option<&Gsub<'_>>,
    gpos: Option<&Gpos<'_>>,
    has_nonzero_coords: bool,
    ascii: &AsciiAuditView<'_>,
    is_mark: &impl Fn(GlyphId) -> bool,
    mut audit_cache: Option<(u64, &mut FaceAuditCache)>,
    buffer: &mut UnicodeBuffer,
) -> Option<PunctProbe> {
    let coords = harf_shaper.coords();
    let (hmtx, hvar, metrics_direct) = if audit_cache.is_some() {
        let hmtx = font.hmtx().ok();
        let hvar = if has_nonzero_coords { font.hvar().ok().flatten() } else { None };
        let direct = hmtx.is_some() && (!has_nonzero_coords || hvar.is_some());
        (hmtx, hvar, direct)
    } else {
        (None, None, false)
    };
    let can_cache_probe = metrics_direct
        && !ascii.gpos_has_alt_rvrn
        && (ascii.has_gdef || gpos.is_some())
        && features.iter().all(Feature::is_global)
        && shaper_plan.matches_single_glyph_plan(tags::LATN, Direction::LeftToRight, features);
    let mut probe_key: Option<(Vec<u64>, usize, bool)> = None;
    let cached_probe = if can_cache_probe && let Some((blob_id, cache)) = audit_cache.as_mut() {
        let mut scratch = std::mem::take(&mut cache.probe_scratch);
        let prev_cap = scratch.capacity();
        if let Some(has_single_gpos) = collect_plan_probe_key(shaper_plan, gsub, gpos, &mut scratch) {
            let hit = cache.punct_mut().0.get_probe(*blob_id, font_index, &scratch);
            if hit.is_some() {
                cache.restore_probe_scratch(scratch, prev_cap);
            } else {
                probe_key = Some((scratch, prev_cap, has_single_gpos));
            }
            hit
        } else {
            cache.restore_probe_scratch(scratch, prev_cap);
            None
        }
    } else {
        None
    };

    let (mut glyph_id, mut base_x_advance) = ([0_u16; PUNCT_COUNT], [0_i32; PUNCT_COUNT]);
    let (mut cmap_gids, mut punct_gid) = ([GlyphId::NOTDEF; PUNCT_COUNT], [GlyphId::NOTDEF; PUNCT_COUNT]);
    let (mut punct_eligible, mut valid_cmap_mask, mut probe_mismatch_mask) = (0_u16, 0_u16, 0_u16);
    let probe_one = |ch: char, buffer: &mut UnicodeBuffer| -> Option<(GlyphId, i32)> {
        let mut probe = std::mem::take(buffer);
        probe.clear();
        probe.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
        probe.add(ch, 0);
        probe.set_direction(Direction::LeftToRight);
        probe.set_script(tags::LATN);
        if let Some(&lang) = language {
            probe.set_language(lang);
        }
        let gbuf = harf_shaper.shape(probe, ShapeOptions::new().plan(Some(shaper_plan)).features(features));
        let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
        let out = if infos.len() == 1
            && positions.len() == 1
            && let Ok(gid16) = u16::try_from(infos[0].glyph_id)
            && gid16 != 0
        {
            let (sg, pos) = (GlyphId::new(gid16), positions[0]);
            (pos.x_offset == 0 && pos.y_offset == 0 && pos.y_advance == 0 && !is_mark(sg))
                .then_some((sg, pos.x_advance))
        } else {
            None
        };
        *buffer = gbuf.clear();
        out
    };

    let mut cmap_ok = true;
    if let (Some(snap), Some(hmtx_ref)) = (cached_probe, hmtx.as_ref()) {
        cmap_gids = snap.cmap_gids;
        punct_gid = snap.punct_gid;
        punct_eligible = snap.init_eligible & !snap.reprobe_mask;
        for (p, &ch) in PUNCT_CHARS.iter().enumerate() {
            if cmap_gids[p] == GlyphId::NOTDEF {
                continue;
            }
            let bit = 1_u16 << p;
            if (snap.reprobe_mask & bit) != 0 {
                punct_gid[p] = GlyphId::NOTDEF;
                if let Some((sg, adv)) = probe_one(ch, buffer) {
                    punct_eligible |= bit;
                    glyph_id[p] = sg.0;
                    base_x_advance[p] = adv;
                    punct_gid[p] = sg;
                }
            } else if (punct_eligible & bit) != 0 {
                let sg = punct_gid[p];
                glyph_id[p] = sg.0;
                base_x_advance[p] = direct_advance(hmtx_ref, hvar, coords, sg);
            }
        }
    } else if let Ok(charmap) = font.cmap() {
        for (p, &ch) in PUNCT_CHARS.iter().enumerate() {
            let Some(cg) = charmap.map(ch) else {
                continue;
            };
            if cg == GlyphId::NOTDEF || is_mark(cg) {
                continue;
            }
            let bit = 1_u16 << p;
            cmap_gids[p] = cg;
            valid_cmap_mask |= bit;
            if let Some((sg, adv)) = probe_one(ch, buffer) {
                punct_eligible |= bit;
                glyph_id[p] = sg.0;
                base_x_advance[p] = adv;
                punct_gid[p] = sg;
                if can_cache_probe
                    && let Some(hmtx_ref) = hmtx.as_ref()
                    && direct_advance(hmtx_ref, hvar, coords, sg) != adv
                {
                    probe_mismatch_mask |= bit;
                }
            }
        }
    } else {
        cmap_ok = false;
    }

    if let (Some((scratch, prev_cap, has_single_gpos)), Some((blob_id, cache))) =
        (probe_key, audit_cache.as_mut())
    {
        if cmap_ok && punct_eligible != 0 {
            let gpos_mask = if has_single_gpos && let Some(gr) = gpos {
                let mut plan_gpos: Vec<u16> = shaper_plan.gpos_plan_entries().map(|e| e.0).collect();
                rune_core::sort::small_sort_unstable_by(&mut plan_gpos, |a, b| a < b);
                plan_gpos.dedup();
                probe_gpos_reprobe_mask(gr, &plan_gpos, &punct_gid, punct_tok, PUNCT_VIRTUAL_MASK)
                    .map_or(PUNCT_ALL_MASK, scan_punct_bits)
            } else {
                0
            };
            let snap = PunctProbeSnapshot {
                init_eligible: punct_eligible,
                reprobe_mask: (probe_mismatch_mask | gpos_mask | !punct_eligible) & valid_cmap_mask,
                cmap_gids,
                punct_gid,
            };
            let (pc, dirty) = cache.punct_mut();
            pc.insert_probe(*blob_id, font_index, &scratch, snap, dirty);
        }
        cache.restore_probe_scratch(scratch, prev_cap);
    }

    (cmap_ok && punct_eligible != 0)
        .then_some(PunctProbe { glyph_id, base_x_advance, cmap_gids, punct_gid, punct_eligible })
}

fn build_punct_reach(
    ascii_reach: AsciiReach<'_>,
    cmap_gids: &[GlyphId; PUNCT_COUNT],
    punct_gid: &[GlyphId; PUNCT_COUNT],
) -> Vec<Vec<GlyphId>> {
    let mut reach = Vec::with_capacity(ALL_SLOTS);
    for slot in 0..TOTAL_SLOTS {
        reach.push(ascii_reach.slot(slot).to_vec());
    }
    for p in 0..PUNCT_COUNT {
        let mut slot_reach = Vec::new();
        let cg = cmap_gids[p];
        if cg != GlyphId::NOTDEF {
            slot_reach.push(cg);
            let sg = punct_gid[p];
            if sg != GlyphId::NOTDEF && sg != cg {
                slot_reach.push(sg);
            }
        }
        reach.push(slot_reach);
    }
    reach
}

#[allow(clippy::too_many_arguments)]
pub(super) fn audit_gsub_cached(
    gsub: &Gsub<'_>,
    font_index: u32,
    ascii: &AsciiAuditView<'_>,
    probed: &PunctProbe,
    is_mark: &impl Fn(GlyphId) -> bool,
    audit_cache: Option<(u64, &mut FaceAuditCache)>,
    st: &mut PunctAudit,
) -> Option<()> {
    if ascii.gsub_active.is_empty() {
        let _ = gsub.lookup_list().ok()?;
        return Some(());
    }
    let Some((blob_id, cache)) = audit_cache else {
        let mut reach = build_punct_reach(ascii.reachable, &probed.cmap_gids, &probed.punct_gid);
        return audit_gsub_punct(gsub, ascii.gsub_active, is_mark, &mut reach, st);
    };
    let key = PunctGsubKeyRef {
        blob_id,
        face_index: font_index,
        ascii_eligible: ascii.eligible,
        punct_eligible: st.punct_eligible,
        cmap_gids: &probed.cmap_gids,
        punct_gid: &probed.punct_gid,
        ascii_reach: ascii.reachable,
        active: ascii.gsub_active,
    };
    if let Some(hit) = cache.punct_mut().0.apply_gsub(key, st) {
        return hit.then_some(());
    }
    let mut reach = build_punct_reach(ascii.reachable, &probed.cmap_gids, &probed.punct_gid);
    let ok = audit_gsub_punct(gsub, ascii.gsub_active, is_mark, &mut reach, st).is_some();
    let (pc, dirty) = cache.punct_mut();
    pc.insert_gsub(key, ok.then_some(&*st), dirty);
    ok.then_some(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn audit_gpos_cached(
    gpos: &Gpos<'_>,
    font_index: u32,
    gpos_var: GposVar<'_>,
    all_gids: &[GlyphId; ALL_SLOTS],
    ascii: &AsciiAuditView<'_>,
    punct_base: &[i32; PUNCT_COUNT],
    audit_cache: Option<(u64, &mut FaceAuditCache)>,
    st: &mut PunctAudit,
) -> Option<Option<PairState>> {
    if ascii.gpos_active.is_empty() {
        let _ = gpos.lookup_list().ok()?;
        return Some(None);
    }
    let run_direct = |st: &mut PunctAudit, rec: Option<&mut PairRecorder>| {
        audit_gpos_punct(gpos, ascii.gpos_active, gpos_var, all_gids, ascii.base_x_advance, punct_base, st, rec)
    };
    let Some((blob_id, cache)) = audit_cache else {
        return run_direct(st, None).map(|out| out.pair_state);
    };
    let key = PunctGposKeyRef {
        blob_id,
        face_index: font_index,
        var_mode: gpos_var_mode(gpos_var),
        ascii_eligible: ascii.eligible,
        in_punct_eligible: st.punct_eligible,
        all_gids,
        active: ascii.gpos_active,
    };
    match cache.punct_mut().0.apply_gpos(key, gpos_var, ascii.base_x_advance, punct_base, st) {
        Some(PunctGposHit::Ok(ps)) => return Some(ps),
        Some(PunctGposHit::Invalid) => return None,
        None => {}
    }
    let mut gpos_st = PunctAudit::new(ascii.eligible, st.punct_eligible);
    let mut recorder = PairRecorder::new();
    let res = run_direct(&mut gpos_st, Some(&mut recorder));
    let can_store = recorder.cacheable && gpos_st.context_rules.len() < MAX_CONTEXT_RULES;
    // Negative entries carry no rule list, so skip caching them whenever GPOS accumulated any
    // contextual rule (a later or combined call at `MAX_CONTEXT_RULES` can drop a different glyph
    // first and keep remaining punctuation or skip a failing lookup).
    let can_store_negative = recorder.cacheable && gpos_st.context_rules.is_empty();
    let fits_rules = gpos_st.context_rules.is_empty()
        || (gpos_st.context_rules.len() < MAX_CONTEXT_RULES
            && st.context_rules.len().saturating_add(gpos_st.context_rules.len()) <= MAX_CONTEXT_RULES);
    match res {
        Some(out) => {
            if out.eligible_after_loop != 0 && can_store {
                let snap = PunctGposSnapshot {
                    eligible_after_loop: out.eligible_after_loop,
                    has_pairs: out.pair_state.is_some(),
                    var_single_mask: out.var_single_mask,
                    ctx_unsafe: gpos_st.ctx_unsafe,
                    edge_unsafe: gpos_st.edge_unsafe,
                    fallback_next_ascii: out.fallback_ascii_after_loop,
                    fallback_next_punct: out.fallback_punct_after_loop,
                    context_rules: gpos_st.context_rules.as_slice().into(),
                    pair_steps: recorder.steps.into_boxed_slice(),
                };
                let (pc, dirty) = cache.punct_mut();
                pc.insert_gpos(key, Some(snap), dirty);
            } else if out.eligible_after_loop == 0 && can_store_negative {
                let (pc, dirty) = cache.punct_mut();
                pc.insert_gpos(key, None, dirty);
            }
            if fits_rules {
                st.merge_gpos(gpos_st);
                Some(out.pair_state)
            } else {
                run_direct(st, None).map(|out| out.pair_state)
            }
        }
        None => {
            if can_store_negative {
                let (pc, dirty) = cache.punct_mut();
                pc.insert_gpos(key, None, dirty);
            }
            if fits_rules { None } else { run_direct(st, None).map(|out| out.pair_state) }
        }
    }
}

#[cfg(test)]
pub(in super::super) fn audit_gpos_for_test(
    gpos: &Gpos<'_>,
    active: &[u16],
    all_gids: &[GlyphId; ALL_SLOTS],
    ascii_eligible: u128,
    punct_eligible: u16,
    prefill_rules: usize,
    audit_cache: Option<(u64, &mut FaceAuditCache)>,
) -> Option<(u16, u128, u128, [u16; ASCII_COUNT], [u128; PUNCT_COUNT], usize)> {
    let mut slot_gid = [GlyphId::NOTDEF; TOTAL_SLOTS];
    slot_gid.copy_from_slice(&all_gids[..TOTAL_SLOTS]);
    let base_ascii = [0_i32; ASCII_COUNT];
    let base_punct = [0_i32; PUNCT_COUNT];
    let empty_reach = [0_u32; TOTAL_SLOTS + 1];
    let ascii = AsciiAuditView {
        gsub_active: &[],
        gpos_active: active,
        has_legacy_kern_active: false,
        gpos_has_alt_rvrn: false,
        has_gdef: false,
        eligible: ascii_eligible,
        slot_gid: &slot_gid,
        base_x_advance: &base_ascii,
        reachable: AsciiReach::Flat { offsets: &empty_reach, gids: &[] },
    };
    let mut st = PunctAudit::new(ascii_eligible, punct_eligible);
    for k in 0..prefill_rules {
        let mut back = [0_u128; super::super::context::MAX_CTX_BACK];
        back[0] = 1_u128 << k;
        let rule = ContextRule {
            in0: 1_u128 << b' ',
            adj_mask: 0,
            back_len: 1,
            rest_len: 0,
            look_len: 0,
            ignore_mask: 0,
            back,
            rest: [0; super::super::context::MAX_CTX_REST],
            look: [0; super::super::context::MAX_CTX_LOOK],
        };
        assert!(push_or_merge_rule(&mut st.context_rules, rule), "prefill rule {k} must fit");
    }
    let var = GposVar { has_nonzero_coords: false, ivs: None, coords: &[] };
    drop(audit_gpos_cached(gpos, 0, var, all_gids, &ascii, &base_punct, audit_cache, &mut st)?);
    Some((
        st.punct_eligible,
        st.ctx_unsafe,
        st.edge_unsafe,
        st.fallback_next_ascii,
        st.fallback_next_punct,
        st.context_rules.len(),
    ))
}
