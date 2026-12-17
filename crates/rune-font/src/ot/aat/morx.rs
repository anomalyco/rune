//! Apple AAT `morx` (extended glyph metamorphosis, v2/v3) reader and execution engine covering
//! subtable types 0 (rearrangement), 1 (contextual), 2 (ligature), 4 (non-contextual), and
//! 5 (insertion).

use alloc::vec::Vec;

use crate::be::{GlyphId, slice_at, tail_at, try_reserve, u16_at, u32_at};
use crate::error::FontError;
use crate::ot::aat::feat::{
    Feat, FeatureSelector, has_ranged_aat_feature, resolve_chain_flags, resolve_cluster_chain_flags,
};
use crate::ot::aat::state::{
    STATE_SOT, StxHeader, advance_state as step_stx, lookup_u16, next_class,
};
use crate::ot::aat::{
    DELETED_GLYPH, MAX_AAT_CHAINS, MAX_AAT_LIG_ACTIONS, MAX_AAT_LIG_STACK, MAX_AAT_SUBTABLES,
    TAG_MORX,
};
use crate::ot::complex::merge_cluster_range;
use crate::ot::context::MAX_CONTEXT_LENGTH;
use crate::ot::features::Feature;
use crate::ot::layout::GlyphInfo;

const COV_VERTICAL: u32 = 0x8000_0000;
const COV_DESCENDING: u32 = 0x4000_0000;
const COV_ALL_DIRECTIONS: u32 = 0x2000_0000;
const COV_LOGICAL: u32 = 0x1000_0000;
const COV_TYPE_MASK: u32 = 0x0000_00FF;

const FLAG_DONT_ADVANCE: u16 = 0x4000;
const REAR_MARK_FIRST: u16 = 0x8000;
const REAR_MARK_LAST: u16 = 0x2000;
const REAR_VERB_MASK: u16 = 0x000F;

const CTX_SET_MARK: u16 = 0x8000;

const LIG_SET_COMPONENT: u16 = 0x8000;
const LIG_PERFORM_ACTION: u16 = 0x2000;
const LIG_ACTION_LAST: u32 = 0x8000_0000;
const LIG_ACTION_STORE: u32 = 0x4000_0000;

const INS_SET_MARK: u16 = 0x8000;
const INS_CURRENT_BEFORE: u16 = 0x0800;
const INS_MARKED_BEFORE: u16 = 0x0400;

/// All 16 AAT rearrangement verbs encoded as `(left_count, right_count, reverse_left, reverse_right)`.
const REARRANGEMENT_VERBS: [(usize, usize, bool, bool); 16] = [
    (0, 0, false, false), // 0: no change
    (1, 0, false, false), // 1: Ax => xA
    (0, 1, false, false), // 2: xD => Dx
    (1, 1, false, false), // 3: AxD => DxA
    (2, 0, false, false), // 4: ABx => xAB
    (2, 0, true, false),  // 5: ABx => xBA
    (0, 2, false, false), // 6: xCD => CDx
    (0, 2, false, true),  // 7: xCD => DCx
    (1, 2, false, false), // 8: AxCD => CDxA
    (1, 2, false, true),  // 9: AxCD => DCxA
    (2, 1, false, false), // 10: ABxD => DxAB
    (2, 1, true, false),  // 11: ABxD => DxBA
    (2, 2, false, false), // 12: ABxCD => CDxAB
    (2, 2, true, false),  // 13: ABxCD => CDxBA
    (2, 2, false, true),  // 14: ABxCD => DCxAB
    (2, 2, true, true),   // 15: ABxCD => DCxBA
];

/// Zero-copy AAT `morx` (extended glyph metamorphosis) table reader supporting versions 2 and 3.
#[derive(Clone, Copy, Debug)]
pub struct Morx<'a> {
    data: &'a [u8],
    version: u16,
    n_chains: u32,
}

impl<'a> Morx<'a> {
    /// Parses a `morx` table (version 2 or 3) from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(TAG_MORX);
        if data.len() < 8 {
            return Err(err);
        }
        let version = u16_at(data, 0).ok_or(err)?;
        if version != 2 && version != 3 {
            return Err(FontError::UnsupportedFormat);
        }
        let n_chains = u32_at(data, 4).ok_or(err)?;
        Ok(Self {
            data,
            version,
            n_chains,
        })
    }

    /// Returns the `morx` table version (`2` or `3`).
    #[inline]
    pub const fn version(&self) -> u16 {
        self.version
    }

    /// Returns the declared number of metamorphosis chains in this table.
    #[inline]
    pub const fn chain_count(&self) -> u32 {
        self.n_chains
    }

    /// Runs all applicable horizontal `morx` chains over logical-order `glyphs`.
    pub(crate) fn apply(
        &self,
        is_rtl: bool,
        selectors: &[FeatureSelector],
        features: &[Feature],
        feat: Option<&Feat<'_>>,
        glyphs: &mut Vec<GlyphInfo>,
        max_len: usize,
        budget: &mut usize,
    ) -> Result<(), FontError> {
        if glyphs.is_empty() || *budget == 0 {
            return Ok(());
        }
        let ranged_aat = has_ranged_aat_feature(features);
        let mut chain_off = 8usize;
        let mut has_deleted = false;
        let chain_limit = (self.n_chains as usize).min(MAX_AAT_CHAINS);

        for _ in 0..chain_limit {
            if *budget == 0 {
                break;
            }
            let (Some(default_flags), Some(chain_len), Some(n_features), Some(n_subtables)) = (
                u32_at(self.data, chain_off),
                u32_at(self.data, chain_off + 4).map(|v| v as usize),
                u32_at(self.data, chain_off + 8).map(|v| v as usize),
                u32_at(self.data, chain_off + 12).map(|v| v as usize),
            ) else {
                break;
            };
            if chain_len < 16 {
                break;
            }
            let Some(chain) = slice_at(self.data, chain_off, chain_len) else {
                break;
            };
            chain_off = match chain_off.checked_add(chain_len) {
                Some(next) => next,
                None => break,
            };
            let Some(feat_bytes) = n_features.checked_mul(12) else {
                continue;
            };
            let Some(feat_slice) = slice_at(chain, 16, feat_bytes) else {
                continue;
            };
            let active_flags = resolve_chain_flags(default_flags, feat_slice, selectors);
            let Some(mut sub_off) = 16usize.checked_add(feat_bytes) else {
                continue;
            };
            for _ in 0..n_subtables.min(MAX_AAT_SUBTABLES) {
                if *budget == 0 {
                    break;
                }
                let (Some(sub_len), Some(coverage), Some(sub_flags)) = (
                    u32_at(chain, sub_off).map(|v| v as usize),
                    u32_at(chain, sub_off + 4),
                    u32_at(chain, sub_off + 8),
                ) else {
                    break;
                };
                if sub_len < 12 {
                    break;
                }
                let Some(sub) = slice_at(chain, sub_off, sub_len) else {
                    break;
                };
                sub_off = match sub_off.checked_add(sub_len) {
                    Some(next) => next,
                    None => break,
                };
                if (coverage & COV_VERTICAL) != 0 && (coverage & COV_ALL_DIRECTIONS) == 0 {
                    continue;
                }
                if !ranged_aat && (sub_flags & active_flags) == 0 {
                    continue;
                }
                let body = &sub[12..];
                let sub_type = (coverage & COV_TYPE_MASK) as u8;
                let descending = (coverage & COV_DESCENDING) != 0;
                let reverse = if (coverage & COV_LOGICAL) != 0 {
                    descending
                } else {
                    is_rtl != descending
                };
                if reverse {
                    glyphs.reverse();
                }
                let res = if ranged_aat {
                    apply_subtable_ranged(
                        sub_type,
                        body,
                        sub_flags,
                        default_flags,
                        feat_slice,
                        features,
                        feat,
                        glyphs,
                        max_len,
                        &mut has_deleted,
                        budget,
                    )
                } else {
                    dispatch_subtable(sub_type, body, glyphs, max_len, &mut has_deleted, budget)
                };
                if reverse {
                    glyphs.reverse();
                }
                res?;
            }
        }
        if has_deleted {
            glyphs.retain(|g| g.gid.0 != DELETED_GLYPH);
        }
        Ok(())
    }
}

fn dispatch_subtable(
    sub_type: u8,
    body: &[u8],
    glyphs: &mut Vec<GlyphInfo>,
    max_len: usize,
    has_deleted: &mut bool,
    budget: &mut usize,
) -> Result<(), FontError> {
    match sub_type {
        0 => apply_rearrangement(body, glyphs, true, budget),
        1 => apply_contextual(body, glyphs, true, has_deleted, budget),
        2 => apply_ligature(body, glyphs, true, has_deleted, budget),
        4 => apply_non_contextual(body, glyphs, has_deleted, budget),
        5 => return apply_insertion(body, glyphs, true, max_len, has_deleted, budget),
        _ => {}
    }
    Ok(())
}

fn apply_subtable_ranged(
    sub_type: u8,
    body: &[u8],
    sub_flags: u32,
    default_flags: u32,
    feat_slice: &[u8],
    features: &[Feature],
    feat: Option<&Feat<'_>>,
    glyphs: &mut Vec<GlyphInfo>,
    max_len: usize,
    has_deleted: &mut bool,
    budget: &mut usize,
) -> Result<(), FontError> {
    let mut i = 0usize;
    while i < glyphs.len() && *budget > 0 {
        let on = |cl: u32| {
            (sub_flags
                & resolve_cluster_chain_flags(
                    default_flags,
                    feat_slice,
                    features,
                    feat,
                    cl as usize,
                ))
                != 0
        };
        if !on(glyphs[i].cluster) {
            i += 1;
            continue;
        }
        let start = i;
        while i < glyphs.len() && on(glyphs[i].cluster) {
            i += 1;
        }
        let end = i;
        // Only emit `CLASS_EOT` at the true end of the buffer, not at interior feature cuts.
        let emit_eot = end == glyphs.len();
        match sub_type {
            0 => apply_rearrangement(body, &mut glyphs[start..end], emit_eot, budget),
            1 => apply_contextual(body, &mut glyphs[start..end], emit_eot, has_deleted, budget),
            2 => apply_ligature(body, &mut glyphs[start..end], emit_eot, has_deleted, budget),
            4 => apply_non_contextual(body, &mut glyphs[start..end], has_deleted, budget),
            5 => {
                let mut sub = Vec::new();
                try_reserve(&mut sub, end - start)?;
                sub.extend_from_slice(&glyphs[start..end]);
                let sub_max = max_len.saturating_sub(glyphs.len() - (end - start));
                apply_insertion(body, &mut sub, emit_eot, sub_max, has_deleted, budget)?;
                let new_len = sub.len();
                glyphs.splice(start..end, sub);
                i = start + new_len;
            }
            _ => {}
        }
    }
    Ok(())
}

fn apply_rearrangement(body: &[u8], glyphs: &mut [GlyphInfo], emit_eot: bool, budget: &mut usize) {
    let Some(stx) = StxHeader::parse(body, 4) else {
        return;
    };
    let mut state = STATE_SOT;
    let mut idx = 0usize;
    let mut start: Option<usize> = None;
    let mut end: Option<usize> = None;
    let mut eot_steps = 0u8;

    while *budget > 0 {
        *budget -= 1;
        let Some((is_eot, class)) = next_class(&stx, glyphs, idx, emit_eot) else {
            break;
        };
        let Some((new_state, flags, _)) = stx.entry(state, class) else {
            break;
        };
        if (flags & REAR_MARK_FIRST) != 0 && !is_eot {
            start = Some(idx);
        }
        if (flags & REAR_MARK_LAST) != 0 {
            end = Some(if is_eot { glyphs.len() } else { idx + 1 });
        }
        let verb = (flags & REAR_VERB_MASK) as usize;
        if verb != 0
            && let (Some(s), Some(e)) = (start, end)
            && s < e
            && e <= glyphs.len()
        {
            rearrange_span(glyphs, s, e, verb);
        }
        if !advance_state(
            &mut state,
            &mut idx,
            &mut eot_steps,
            new_state,
            flags,
            is_eot,
        ) {
            break;
        }
    }
}

fn rearrange_span(glyphs: &mut [GlyphInfo], start: usize, end: usize, verb: usize) {
    let (l, r, rev_l, rev_r) = REARRANGEMENT_VERBS[verb];
    let len = end - start;
    if len < l + r || len > MAX_CONTEXT_LENGTH || (l == 0 && r == 0) {
        return;
    }
    let mut left = [GlyphInfo::default(); 2];
    let mut right = [GlyphInfo::default(); 2];
    left[..l].copy_from_slice(&glyphs[start..start + l]);
    right[..r].copy_from_slice(&glyphs[end - r..end]);
    if rev_l && l == 2 {
        left.swap(0, 1);
    }
    if rev_r && r == 2 {
        right.swap(0, 1);
    }
    glyphs.copy_within(start + l..end - r, start + r);
    glyphs[start..start + r].copy_from_slice(&right[..r]);
    glyphs[end - l..end].copy_from_slice(&left[..l]);
    merge_cluster_range(glyphs, start, end);
}

fn apply_contextual(
    body: &[u8],
    glyphs: &mut [GlyphInfo],
    emit_eot: bool,
    has_deleted: &mut bool,
    budget: &mut usize,
) {
    let Some(stx) = StxHeader::parse(body, 8) else {
        return;
    };
    let Some(subst_tables) = u32_at(body, StxHeader::LEN).and_then(|o| tail_at(body, o as usize))
    else {
        return;
    };
    let mut state = STATE_SOT;
    let mut idx = 0usize;
    let mut mark: Option<usize> = None;
    let mut eot_steps = 0u8;

    while *budget > 0 {
        *budget -= 1;
        let Some((is_eot, class)) = next_class(&stx, glyphs, idx, emit_eot) else {
            break;
        };
        let Some((new_state, flags, extra)) = stx.entry(state, class) else {
            break;
        };
        let (Some(mark_idx), Some(curr_idx)) = (u16_at(extra, 0), u16_at(extra, 2)) else {
            break;
        };
        if mark_idx != 0xFFFF
            && let Some(m) = mark
            && m < glyphs.len()
            && let Some(gid) = lookup_subst_table(subst_tables, mark_idx, glyphs[m].gid.0)
        {
            glyphs[m].gid = GlyphId(gid);
            glyphs[m].substituted = true;
            *has_deleted |= gid == DELETED_GLYPH;
        }
        if curr_idx != 0xFFFF
            && !is_eot
            && let Some(gid) = lookup_subst_table(subst_tables, curr_idx, glyphs[idx].gid.0)
        {
            glyphs[idx].gid = GlyphId(gid);
            glyphs[idx].substituted = true;
            *has_deleted |= gid == DELETED_GLYPH;
        }
        if (flags & CTX_SET_MARK) != 0 && !is_eot {
            mark = Some(idx);
        }
        if !advance_state(
            &mut state,
            &mut idx,
            &mut eot_steps,
            new_state,
            flags,
            is_eot,
        ) {
            break;
        }
    }
}

#[inline]
fn lookup_subst_table(subst_tables: &[u8], table_idx: u16, gid: u16) -> Option<u16> {
    let off = (table_idx as usize)
        .checked_mul(4)
        .and_then(|o| u32_at(subst_tables, o))? as usize;
    lookup_u16(tail_at(subst_tables, off)?, gid)
}

fn apply_ligature(
    body: &[u8],
    glyphs: &mut [GlyphInfo],
    emit_eot: bool,
    has_deleted: &mut bool,
    budget: &mut usize,
) {
    let Some(stx) = StxHeader::parse(body, 6) else {
        return;
    };
    let (Some(lig_actions), Some(components), Some(ligatures)) = (
        u32_at(body, 16).and_then(|o| tail_at(body, o as usize)),
        u32_at(body, 20).and_then(|o| tail_at(body, o as usize)),
        u32_at(body, 24).and_then(|o| tail_at(body, o as usize)),
    ) else {
        return;
    };
    let mut state = STATE_SOT;
    let mut idx = 0usize;
    let mut stack = [0usize; MAX_AAT_LIG_STACK];
    let mut stack_len = 0usize;
    let mut eot_steps = 0u8;

    while *budget > 0 {
        *budget -= 1;
        let Some((is_eot, class)) = next_class(&stx, glyphs, idx, emit_eot) else {
            break;
        };
        let Some((new_state, flags, extra)) = stx.entry(state, class) else {
            break;
        };
        if (flags & LIG_SET_COMPONENT) != 0 && !is_eot {
            // Avoid duplicating the top component across `DONT_ADVANCE` transitions.
            if stack_len == 0 || stack[stack_len - 1] != idx {
                if stack_len == MAX_AAT_LIG_STACK {
                    stack.copy_within(1..MAX_AAT_LIG_STACK, 0);
                    stack_len -= 1;
                }
                stack[stack_len] = idx;
                stack_len += 1;
            }
        }
        if (flags & LIG_PERFORM_ACTION) != 0
            && let Some(start_action) = u16_at(extra, 0)
        {
            run_ligature_actions(
                start_action as usize,
                lig_actions,
                components,
                ligatures,
                &mut stack,
                &mut stack_len,
                glyphs,
                has_deleted,
            );
        }
        if !advance_state(
            &mut state,
            &mut idx,
            &mut eot_steps,
            new_state,
            flags,
            is_eot,
        ) {
            break;
        }
    }
}

fn run_ligature_actions(
    mut action_idx: usize,
    lig_actions: &[u8],
    components: &[u8],
    ligatures: &[u8],
    stack: &mut [usize; MAX_AAT_LIG_STACK],
    stack_len: &mut usize,
    glyphs: &mut [GlyphInfo],
    has_deleted: &mut bool,
) {
    let mut cursor = *stack_len;
    let mut lig_idx = 0u32;
    let mut pending = [0usize; MAX_AAT_LIG_STACK];
    let mut pending_len = 0usize;
    let mut stored = [0usize; MAX_AAT_LIG_STACK];
    let mut stored_len = 0usize;

    for _ in 0..MAX_AAT_LIG_ACTIONS {
        if cursor == 0 {
            *stack_len = 0;
            break;
        }
        cursor -= 1;
        let pos = stack[cursor];
        if pos >= glyphs.len() {
            break;
        }
        let Some(action) = action_idx
            .checked_mul(4)
            .and_then(|o| u32_at(lig_actions, o))
        else {
            break;
        };
        action_idx = action_idx.saturating_add(1);
        let offset = ((action << 2) as i32) >> 2;
        let comp_idx = (glyphs[pos].gid.0 as i64) + (offset as i64);
        if comp_idx < 0 {
            break;
        }
        let Some(comp_val) = usize::try_from(comp_idx)
            .ok()
            .and_then(|i| i.checked_mul(2))
            .and_then(|o| u16_at(components, o))
        else {
            break;
        };
        let Some(next_lig) = lig_idx.checked_add(comp_val as u32) else {
            break;
        };
        lig_idx = next_lig;
        let is_last = (action & LIG_ACTION_LAST) != 0;
        let is_store = (action & LIG_ACTION_STORE) != 0;
        if is_last || is_store {
            let Some(lig_gid) = (lig_idx as usize)
                .checked_mul(2)
                .and_then(|o| u16_at(ligatures, o))
            else {
                break;
            };
            glyphs[pos].gid = GlyphId(lig_gid);
            glyphs[pos].substituted = true;
            *has_deleted |= lig_gid == DELETED_GLYPH;
            let (mut min_pos, mut max_pos) = (pos, pos);
            for &dp in &pending[..pending_len] {
                glyphs[dp].gid = GlyphId(DELETED_GLYPH);
                *has_deleted = true;
                min_pos = min_pos.min(dp);
                max_pos = max_pos.max(dp);
            }
            pending_len = 0;
            if min_pos < max_pos {
                merge_cluster_range(glyphs, min_pos, max_pos + 1);
            }
            if stored_len < MAX_AAT_LIG_STACK {
                stored[stored_len] = pos;
                stored_len += 1;
            }
            *stack_len = cursor;
        } else if pending_len < MAX_AAT_LIG_STACK {
            pending[pending_len] = pos;
            pending_len += 1;
        }
        if is_last {
            break;
        }
    }
    for &sp in stored[..stored_len].iter().rev() {
        if *stack_len < MAX_AAT_LIG_STACK {
            stack[*stack_len] = sp;
            *stack_len += 1;
        }
    }
}

fn apply_non_contextual(
    body: &[u8],
    glyphs: &mut [GlyphInfo],
    has_deleted: &mut bool,
    budget: &mut usize,
) {
    for g in glyphs {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        if let Some(new_gid) = lookup_u16(body, g.gid.0) {
            g.gid = GlyphId(new_gid);
            g.substituted = true;
            *has_deleted |= new_gid == DELETED_GLYPH;
        }
    }
}

fn apply_insertion(
    body: &[u8],
    glyphs: &mut Vec<GlyphInfo>,
    emit_eot: bool,
    max_len: usize,
    has_deleted: &mut bool,
    budget: &mut usize,
) -> Result<(), FontError> {
    let Some(stx) = StxHeader::parse(body, 8) else {
        return Ok(());
    };
    let Some(actions) = u32_at(body, StxHeader::LEN).and_then(|o| tail_at(body, o as usize)) else {
        return Ok(());
    };
    let mut state = STATE_SOT;
    let mut idx = 0usize;
    let mut mark: Option<usize> = None;
    let mut eot_steps = 0u8;

    while *budget > 0 {
        *budget -= 1;
        let Some((is_eot, class)) = next_class(&stx, glyphs, idx, emit_eot) else {
            break;
        };
        let Some((new_state, flags, extra)) = stx.entry(state, class) else {
            break;
        };
        let (Some(curr_idx), Some(mark_idx)) = (u16_at(extra, 0), u16_at(extra, 2)) else {
            break;
        };
        let mut post_mark_inserted = 0usize;
        let mark_count = (flags & 0x001F) as usize;
        if mark_idx != 0xFFFF
            && mark_count > 0
            && let Some(m) = mark
            && m < glyphs.len()
        {
            let before = (flags & INS_MARKED_BEFORE) != 0;
            let at = if before { m } else { m + 1 };
            if insert_glyphs(
                glyphs,
                at,
                m,
                actions,
                mark_idx as usize,
                mark_count,
                max_len,
                has_deleted,
            )? {
                if at <= idx {
                    idx += mark_count;
                } else if at == idx + 1 {
                    post_mark_inserted = mark_count;
                }
                if before {
                    mark = Some(m + mark_count);
                }
            }
        }
        if (flags & INS_SET_MARK) != 0 && !is_eot && idx < glyphs.len() {
            mark = Some(idx);
        }
        let curr_count = ((flags >> 5) & 0x001F) as usize;
        if curr_idx != 0xFFFF && curr_count > 0 && !is_eot && idx < glyphs.len() {
            let before = (flags & INS_CURRENT_BEFORE) != 0;
            let at = if before { idx } else { idx + 1 };
            if insert_glyphs(
                glyphs,
                at,
                idx,
                actions,
                curr_idx as usize,
                curr_count,
                max_len,
                has_deleted,
            )? {
                if let Some(m) = mark
                    && at <= m
                {
                    mark = Some(m + curr_count);
                }
                if (flags & FLAG_DONT_ADVANCE) == 0 {
                    idx += curr_count;
                } else if !before {
                    idx += 1;
                }
            }
        }
        if !is_eot && (flags & FLAG_DONT_ADVANCE) == 0 {
            idx += post_mark_inserted;
        }
        if !advance_state(
            &mut state,
            &mut idx,
            &mut eot_steps,
            new_state,
            flags,
            is_eot,
        ) {
            break;
        }
    }
    Ok(())
}

fn insert_glyphs(
    glyphs: &mut Vec<GlyphInfo>,
    at: usize,
    template_idx: usize,
    actions: &[u8],
    action_idx: usize,
    count: usize,
    max_len: usize,
    has_deleted: &mut bool,
) -> Result<bool, FontError> {
    let (Some(byte_off), Some(byte_len)) = (action_idx.checked_mul(2), count.checked_mul(2)) else {
        return Ok(false);
    };
    let Some(end) = byte_off.checked_add(byte_len) else {
        return Ok(false);
    };
    let Some(raw) = actions.get(byte_off..end) else {
        return Ok(false);
    };
    let new_len = glyphs
        .len()
        .checked_add(count)
        .ok_or(FontError::ExpansionLimitExceeded)?;
    if new_len > max_len {
        return Err(FontError::ExpansionLimitExceeded);
    }
    let src = glyphs[template_idx];
    try_reserve(glyphs, count)?;
    let template = GlyphInfo {
        cluster: src.cluster,
        codepoint: src.codepoint,
        mask: src.mask,
        feat_mask: src.feat_mask,
        substituted: true,
        ..GlyphInfo::default()
    };
    glyphs.splice(at..at, core::iter::repeat_n(template, count));
    for i in 0..count {
        if let Some(gid) = u16_at(raw, i * 2) {
            glyphs[at + i].gid = GlyphId(gid);
            *has_deleted |= gid == DELETED_GLYPH;
        }
    }
    Ok(true)
}

#[inline]
fn advance_state(
    state: &mut u16,
    idx: &mut usize,
    eot: &mut u8,
    ns: u16,
    fl: u16,
    e: bool,
) -> bool {
    step_stx(state, idx, eot, ns, (fl & FLAG_DONT_ADVANCE) != 0, e)
}
