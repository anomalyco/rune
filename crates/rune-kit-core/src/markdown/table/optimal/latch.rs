//! Explicit streaming and resize stability state machine for [`super::super::TableShrink::Optimal`].

use std::cell::RefCell;
use std::hash::Hash;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_core::machine::Effects;

use super::{END_BLEED_CAP, TableBleed};
use crate::budget::Budget;
use crate::markdown::cache::MARKDOWN_GAUGE;
use crate::markdown::memo::PairHasher;
use crate::markdown::render::finish_view_doc_id;
use crate::markdown::{MarkdownStyle, Renderer, TableShrink};

const LATCH_BYTES: usize = 64 << 10;
const LATCH_INDEX_BYTES: usize = 16 << 10;
const MAX_DOC_TABLES: usize = 64;
const MAX_STREAM_BLOCKS: usize = 128;

/// Process-wide fast-path flag (no TLS slot) skipping `latch_slot()` and `finish_view_doc_id`
/// until at least one top-level `EndFirst` optimal table has been latched.
static HAS_ANY_END_FIRST: AtomicBool = AtomicBool::new(false);
/// Schmitt-trigger deadband (in logical points) around `end_wall` on settle and window resize.
pub(in crate::markdown::table) const RESIZE_HYSTERESIS: f32 = 24.0;
/// Maximum per-column delta (in logical points) absorbed by streaming column-width damping.
pub(in crate::markdown::table) const DAMP_EPS: f32 = 6.0;

/// Horizontal placement regime under [`super::TableBleed::EndFirst`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(in crate::markdown::table) enum Regime {
    #[default]
    InColumn = 0,
    BleedEnd = 1,
    Centered = 2,
}

/// Per-table latch state.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::markdown::table) enum State {
    #[default]
    Empty,
    /// Table has mounted during streaming (header-only or `open_first`), without latching
    /// tentative widths, regime, or compact mode yet.
    Tentative { text_w: f32 },
    Streaming {
        regime: Regime,
        compact: bool,
        snapped_col: bool,
        widths: Box<[f32]>,
        card_w: f32,
        over: bool,
        text_w: f32,
        pw: f32,
    },
    Settled {
        regime: Regime,
        compact: bool,
        ideal_w: f32,
        last_text_w: f32,
        last_pw: f32,
    },
}

/// Input event fed into [`step`] once per optimal table layout solve.
#[derive(Clone, Copy, Debug)]
pub(in crate::markdown::table) enum Event<'a> {
    StreamFrame {
        proposed_regime: Regime,
        proposed_compact: bool,
        proposed_snapped: bool,
        proposed_widths: &'a [f32],
        proposed_card_w: f32,
        proposed_over: bool,
        row_count: usize,
        open_first: bool,
        text_w: f32,
        pw: f32,
        end_wall: f32,
        phys_end_wall: f32,
        sum_lo_card: f32,
        /// `true` when `prev_widths` still fits every sampled atomic cell, introduces no new
        /// mid-token hard break, and does not overflow.
        prev_valid: bool,
        /// `true` when the new solve beats `prev_widths` by the cost-margin hysteresis threshold.
        cost_improves: bool,
    },
    SettleFrame {
        proposed_regime: Regime,
        proposed_compact: bool,
        card_w: f32,
        ideal_w: f32,
        text_w: f32,
        pw: f32,
        end_wall: f32,
        phys_end_wall: f32,
    },
}

/// Outcome directives returned by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::markdown::table) enum Effect {
    UseRegime(Regime),
    KeepWidths,
    /// First streaming frame as a `Block::Table`: skip `outer_motion` on the outer frame so a
    /// `Block::Para -> Block::Table` transition reusing the same block `NodeId` snaps straight to
    /// the prose start edge instead of springing from the paragraph's old local `x`/`w`.
    SnapMount,
}

/// Pre-solve hints read from an active streaming latch entry.
#[derive(Clone, Debug)]
pub(super) struct StreamHints {
    pub(super) regime: Regime,
    pub(super) compact: bool,
    pub(super) snapped_col: bool,
    pub(super) widths: Box<[f32]>,
    pub(super) card_w: f32,
}

#[inline]
fn apply_end_wall_hysteresis(
    prev: Regime,
    proposed: Regime,
    card_w: f32,
    ideal_w: f32,
    pw: f32,
    end_wall: f32,
    phys_end_wall: f32,
) -> Regime {
    if card_w <= pw + 0.5 {
        return Regime::InColumn;
    }
    let test_w = card_w.max(ideal_w);
    match prev {
        Regime::BleedEnd
            if test_w <= end_wall + RESIZE_HYSTERESIS && test_w <= phys_end_wall + 0.5 =>
        {
            Regime::BleedEnd
        }
        Regime::Centered if test_w >= end_wall - RESIZE_HYSTERESIS => Regime::Centered,
        _ => proposed,
    }
}

/// Pure transition function for the optimal table latch state machine.
pub(in crate::markdown::table) fn step(state: &mut State, event: Event<'_>) -> Effects<Effect> {
    match event {
        Event::StreamFrame {
            proposed_regime,
            proposed_compact,
            proposed_snapped,
            proposed_widths,
            proposed_card_w,
            proposed_over,
            row_count,
            open_first,
            text_w,
            pw,
            end_wall,
            phys_end_wall,
            sum_lo_card,
            prev_valid,
            cost_improves,
        } => {
            let first_mount = match *state {
                State::Empty => true,
                State::Tentative { text_w: prev_tw } => (prev_tw - text_w).abs() > 1.0,
                _ => false,
            };
            // Header-only and `open_first` frames are tentative: never promote voluntarily and
            // never write tentative widths/regime/compact into the monotonic latch.
            if row_count == 0 || open_first {
                let mut regime = if sum_lo_card <= pw + 0.5 {
                    Regime::InColumn
                } else if sum_lo_card <= end_wall + 0.5 && proposed_card_w <= phys_end_wall + 0.5 {
                    proposed_regime.min(Regime::BleedEnd)
                } else {
                    proposed_regime
                };
                if regime == Regime::BleedEnd && proposed_card_w > phys_end_wall + 0.5 {
                    regime = Regime::Centered;
                }
                if first_mount {
                    *state = State::Tentative { text_w };
                    return Effects::two(Effect::UseRegime(regime), Effect::SnapMount);
                }
                return Effects::one(Effect::UseRegime(regime));
            }

            let mut regime = proposed_regime;
            if let State::Streaming {
                regime: prev_r,
                compact: prev_c,
                snapped_col: prev_snap,
                widths: prev_w,
                card_w: prev_card,
                over: prev_over,
                text_w: prev_tw,
                pw: prev_pw,
            } = state
            {
                let same_pane = (*prev_tw - text_w).abs() <= 1.0 && (*prev_pw - pw).abs() <= 0.5;
                if same_pane {
                    regime = regime.max(*prev_r);
                    if regime == Regime::BleedEnd && proposed_card_w > phys_end_wall + 0.5 {
                        regime = Regime::Centered;
                    }
                    let compact = proposed_compact || *prev_c;
                    let snapped_col = proposed_snapped || *prev_snap;
                    let same_mode = regime == *prev_r
                        && compact == *prev_c
                        && proposed_over == *prev_over
                        && !proposed_over
                        && prev_w.len() == proposed_widths.len();
                    if same_mode && prev_valid {
                        let tiny = prev_w
                            .iter()
                            .zip(proposed_widths)
                            .all(|(&a, &b)| (a - b).abs() < DAMP_EPS);
                        if tiny || !cost_improves {
                            *prev_snap = snapped_col;
                            return Effects::two(Effect::UseRegime(regime), Effect::KeepWidths);
                        }
                    }
                    let card_w = proposed_card_w.max(*prev_card);
                    *state = State::Streaming {
                        regime,
                        compact,
                        snapped_col,
                        widths: proposed_widths.into(),
                        card_w,
                        over: proposed_over,
                        text_w,
                        pw,
                    };
                    return Effects::one(Effect::UseRegime(regime));
                }
            }

            if regime == Regime::BleedEnd && proposed_card_w > phys_end_wall + 0.5 {
                regime = Regime::Centered;
            }
            *state = State::Streaming {
                regime,
                compact: proposed_compact,
                snapped_col: proposed_snapped,
                widths: proposed_widths.into(),
                card_w: proposed_card_w,
                over: proposed_over,
                text_w,
                pw,
            };
            if first_mount {
                Effects::two(Effect::UseRegime(regime), Effect::SnapMount)
            } else {
                Effects::one(Effect::UseRegime(regime))
            }
        }
        Event::SettleFrame {
            proposed_regime,
            proposed_compact,
            card_w,
            ideal_w,
            text_w,
            pw,
            end_wall,
            phys_end_wall,
        } => {
            let regime = match state {
                // First-seen or tentative-only settled table: pure deterministic layout.
                State::Empty | State::Tentative { .. } => proposed_regime,
                State::Streaming { regime: prev_r, .. } => {
                    apply_end_wall_hysteresis(*prev_r, proposed_regime, card_w, ideal_w, pw, end_wall, phys_end_wall)
                }
                State::Settled { regime: prev_r, last_pw, .. } => {
                    if (*last_pw - pw).abs() < 0.5 {
                        apply_end_wall_hysteresis(*prev_r, proposed_regime, card_w, ideal_w, pw, end_wall, phys_end_wall)
                    } else {
                        proposed_regime
                    }
                }
            };
            *state = State::Settled {
                regime,
                compact: proposed_compact,
                ideal_w,
                last_text_w: text_w,
                last_pw: pw,
            };
            Effects::one(Effect::UseRegime(regime))
        }
    }
}

#[derive(Clone, Default)]
struct DocIndex {
    /// Top-level `EndFirst` table latch keys belonging to this document.
    keys: Vec<(u64, u64)>,
    /// Top-level block indices whose initial streaming `SnapMount` frame has already run.
    stream_blocks: Vec<usize>,
    /// Non-zero when the latest [`advance_settled_doc`] kept a table on a hysteresis-overridden
    /// regime or saw a pending `Streaming` entry about to settle.
    override_stamp: u64,
}

impl DocIndex {
    fn byte_size(&self) -> usize {
        size_of::<Self>()
            + self.keys.capacity() * size_of::<(u64, u64)>()
            + self.stream_blocks.capacity() * size_of::<usize>()
    }
}

struct LatchCache {
    entries: Budget<(u64, u64), State>,
    by_doc: Budget<u64, DocIndex>,
}

impl LatchCache {
    fn new() -> Self {
        Self {
            entries: Budget::per_runtime_with_gauge(LATCH_BYTES, &MARKDOWN_GAUGE),
            by_doc: Budget::per_runtime_with_gauge(LATCH_INDEX_BYTES, &MARKDOWN_GAUGE),
        }
    }

    fn prune_docs(&mut self) {
        if self.by_doc.keys().next().is_none() {
            return;
        }
        if self.entries.keys().next().is_none() {
            self.by_doc.rest_clear();
            return;
        }
        let ids: Vec<u64> = self.by_doc.keys().copied().collect();
        for id in ids {
            let Some(idx) = self.by_doc.peek(&id) else { continue };
            let has_live = idx.keys.iter().any(|k| self.entries.peek(k).is_some());
            if !has_live && idx.stream_blocks.is_empty() {
                self.by_doc.remove(&id);
            }
        }
    }

    fn rest(&mut self, commit_gen: u64) {
        self.entries.rest_at(commit_gen);
        self.by_doc.rest_at(commit_gen);
        self.prune_docs();
    }

    fn trim_unused(&mut self, commit_gen: u64) {
        self.entries.trim_unused_at(commit_gen);
        self.by_doc.trim_unused_at(commit_gen);
        self.prune_docs();
    }
}

fn latch_slot() -> Rc<RefCell<LatchCache>> {
    rune::runtime_slot_with_trim(LatchCache::new, Some(LatchCache::rest), Some(LatchCache::trim_unused))
}

/// Builds a collision-free per-table latch key, returning `None` outside a live runtime or when
/// neither `doc_id` nor `fence_doc` is present.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn make_key(
    doc_id: Option<u64>,
    top_block: usize,
    sub_table: usize,
    top_level: bool,
    filter_hash: u64,
    head_rkey: (u64, u64),
    bleed: TableBleed,
    n: usize,
) -> Option<(u64, u64)> {
    let doc_id = doc_id?;
    if rune::current_runtime_id() == 0 {
        return None;
    }
    let mut h = PairHasher::new();
    (doc_id, top_block, sub_table, top_level, filter_hash, head_rkey, bleed, n).hash(&mut h);
    Some(h.finish128())
}

pub(super) fn peek_streaming_hints(key: (u64, u64), text_w: f32, pw: f32) -> Option<StreamHints> {
    let slot = latch_slot();
    let mut guard = slot.borrow_mut();
    match guard.entries.get(&key)? {
        State::Streaming { regime, compact, snapped_col, widths, card_w, text_w: tw, pw: p, .. }
            if (*tw - text_w).abs() <= 1.0 && (*p - pw).abs() <= 0.5 =>
        {
            Some(StreamHints {
                regime: *regime,
                compact: *compact,
                snapped_col: *snapped_col,
                widths: widths.clone(),
                card_w: *card_w,
            })
        }
        _ => None,
    }
}

pub(super) fn apply_event(
    key: (u64, u64),
    doc_id: Option<u64>,
    top_block: usize,
    track_end_first: bool,
    event: Event<'_>,
) -> Effects<Effect> {
    let is_stream = matches!(event, Event::StreamFrame { .. });
    let verifying = cfg!(debug_assertions) && rune::memo::is_verifying();
    let slot = latch_slot();
    let mut guard = slot.borrow_mut();
    let mut st = (if verifying { guard.entries.peek(&key) } else { guard.entries.get(&key) })
        .cloned()
        .unwrap_or_default();
    let effects = step(&mut st, event);
    if verifying || matches!(st, State::Empty) {
        return effects;
    }
    let extra = match &st {
        State::Streaming { widths, .. } => widths.len() * size_of::<f32>(),
        State::Empty | State::Tentative { .. } | State::Settled { .. } => 0,
    };
    guard.entries.insert(key, st, size_of::<State>() + extra);
    if let Some(id) = doc_id
        && (track_end_first || is_stream)
    {
        let mut doc = guard.by_doc.get(&id).cloned().unwrap_or_default();
        let mut changed = false;
        if track_end_first {
            HAS_ANY_END_FIRST.store(true, Ordering::Relaxed);
            if !doc.keys.contains(&key) && doc.keys.len() < MAX_DOC_TABLES {
                doc.keys.push(key);
                changed = true;
            }
        }
        if is_stream && !doc.stream_blocks.contains(&top_block) && doc.stream_blocks.len() < MAX_STREAM_BLOCKS {
            doc.stream_blocks.push(top_block);
            changed = true;
        }
        if changed {
            let sz = doc.byte_size();
            guard.by_doc.insert(id, doc, sz);
        }
    }
    effects
}

/// Advances every tracked top-level `EndFirst` settled table latch for `doc_id` before
/// `memo::cached` runs, returning a non-zero stamp iff at least one table's regime is overridden
/// by hysteresis (or is still transitioning out of `State::Streaming`).
pub(in crate::markdown) fn advance_settled_doc(doc_id: u64, text_w: f32, pw: f32) -> u64 {
    if !HAS_ANY_END_FIRST.load(Ordering::Relaxed) || rune::current_runtime_id() == 0 {
        return 0;
    }
    let verifying = cfg!(debug_assertions) && rune::memo::is_verifying();
    let slot = latch_slot();
    let mut guard = slot.borrow_mut();
    let Some(mut doc) = (if verifying { guard.by_doc.peek(&doc_id) } else { guard.by_doc.get(&doc_id) }).cloned() else {
        return 0;
    };
    let had_stream_blocks = !doc.stream_blocks.is_empty();
    doc.stream_blocks.clear();
    let g = ((text_w - pw) * 0.5).max(0.0);
    let end_wall = pw + g.min(END_BLEED_CAP);
    let phys_end_wall = pw + g;
    let mut h = PairHasher::new();
    let mut any_override = false;
    let orig_len = doc.keys.len();
    let mut kept = Vec::with_capacity(orig_len);
    for key in doc.keys {
        let Some(st) = (if verifying { guard.entries.peek(&key) } else { guard.entries.get(&key) }).cloned() else {
            continue;
        };
        match st {
            State::Settled { regime, compact, ideal_w, last_text_w, last_pw } => {
                let proposed = if text_w <= pw + 0.5 || ideal_w <= pw + 0.5 {
                    Regime::InColumn
                } else if ideal_w <= end_wall + 0.5 {
                    Regime::BleedEnd
                } else {
                    Regime::Centered
                };
                let next = if text_w <= pw + 0.5 {
                    Regime::InColumn
                } else if (last_pw - pw).abs() < 0.5 {
                    apply_end_wall_hysteresis(regime, proposed, ideal_w, ideal_w, pw, end_wall, phys_end_wall)
                } else {
                    proposed
                };
                if !verifying
                    && (next != regime || (last_text_w - text_w).abs() > 0.01 || (last_pw - pw).abs() > 0.01)
                {
                    guard.entries.insert(
                        key,
                        State::Settled { regime: next, compact, ideal_w, last_text_w: text_w, last_pw: pw },
                        size_of::<State>(),
                    );
                }
                if next != proposed {
                    any_override = true;
                    (key, next).hash(&mut h);
                }
                kept.push(key);
            }
            State::Streaming { regime, .. } => {
                // Keep `Streaming` intact for `solve_optimal`'s `SettleFrame`, and tag the stamp
                // so a `Streaming -> Settled` hysteresis override never poisons the pure `0` key.
                any_override = true;
                (0x5354_524Du32, key, regime).hash(&mut h);
                kept.push(key);
            }
            State::Tentative { .. } => kept.push(key),
            State::Empty => {}
        }
    }
    let stamp = if any_override {
        let (a, b) = h.finish128();
        (a ^ b) | 1
    } else {
        0
    };
    if verifying {
        return stamp;
    }
    if kept.is_empty() {
        guard.by_doc.remove(&doc_id);
    } else if kept.len() != orig_len || doc.override_stamp != stamp || had_stream_blocks {
        doc.keys = kept;
        doc.override_stamp = stamp;
        let sz = doc.byte_size();
        guard.by_doc.insert(doc_id, doc, sz);
    }
    stamp
}

/// Fast-path pre-memo entry point for [`crate::markdown::Markdown::render_inner`]. Avoids hashing
/// `view_doc_slot` unless an `EndFirst` optimal table has actually been latched.
#[inline]
pub(in crate::markdown) fn maybe_advance_settled_doc(
    style: &MarkdownStyle,
    fence_doc: &mut Option<u64>,
    view_doc_slot: Option<(u64, u64, u32)>,
) -> u64 {
    if !HAS_ANY_END_FIRST.load(Ordering::Relaxed)
        || style.table_shrink != TableShrink::Optimal
        || style.table_bleed != TableBleed::EndFirst
        || !style.prose_center
    {
        return 0;
    }
    let (Some(tw), Some(cpw)) = (style.text_width, style.prose_width) else {
        return 0;
    };
    let id = match *fence_doc {
        Some(id) => id,
        None => {
            let Some(slot) = view_doc_slot else { return 0 };
            let id = finish_view_doc_id(slot);
            *fence_doc = Some(id);
            id
        }
    };
    let text_w = tw.max(0.0);
    advance_settled_doc(id, text_w, cpw.min(text_w))
}

#[inline]
fn doc_override_stamp(doc_id: Option<u64>) -> u64 {
    if !HAS_ANY_END_FIRST.load(Ordering::Relaxed) || rune::current_runtime_id() == 0 {
        return 0;
    }
    let Some(id) = doc_id else { return 0 };
    let slot = latch_slot();
    let guard = slot.borrow();
    guard.by_doc.peek(&id).map_or(0, |d| d.override_stamp)
}

#[inline]
fn is_streaming_latched(doc_id: Option<u64>, top_block: usize) -> bool {
    if rune::current_runtime_id() == 0 {
        return true;
    }
    let Some(id) = doc_id else { return true };
    let slot = latch_slot();
    let guard = slot.borrow();
    guard.by_doc.peek(&id).is_some_and(|d| d.stream_blocks.contains(&top_block))
}

impl Renderer<'_> {
    /// Mixes any active `EndFirst` hysteresis override stamp into a table-bearing memo digest, and
    /// returns `false` on the unlatched first streaming frame so a one-shot `SnapMount` is never
    /// stored in `memo::cached`.
    #[inline]
    pub(in crate::markdown) fn hash_optimal_table_memo(&self, h: &mut PairHasher) -> bool {
        if self.s.table_shrink != TableShrink::Optimal || !self.scroll_wide {
            return true;
        }
        let doc = self.doc_id.or(self.fence_doc);
        if self.streaming {
            return is_streaming_latched(doc, self.current_top_block.get());
        }
        if self.s.table_bleed == TableBleed::EndFirst && self.s.prose_center {
            let stamp = doc_override_stamp(doc);
            if stamp != 0 {
                stamp.hash(h);
            }
        }
        true
    }
}