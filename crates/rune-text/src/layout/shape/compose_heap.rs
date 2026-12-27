//! `O(K log K)` per-property max-heap sweep for [`SpanArena`] when many spans overlap.

#![forbid(unsafe_code)]

use std::collections::BinaryHeap;

use crate::engine::{FamilyStack, SpanInput};

use super::{Prop, SpanArena, SpanSink};

const PROP_KINDS: usize = 16;

#[inline]
fn prop_kind(prop: &Prop) -> usize {
    match prop {
        Prop::SpanId(_) => 0,
        Prop::Families(_) => 1,
        Prop::FontSize(_) => 2,
        Prop::Weight(_) => 3,
        Prop::FontStyle(_) => 4,
        Prop::LineHeight(_) => 5,
        Prop::VerticalAlign(_) => 6,
        Prop::LetterSpacing(_) => 7,
        Prop::WordSpacing(_) => 8,
        Prop::MonoShiftPx(_) => 9,
        Prop::SynthBold(_) => 10,
        Prop::Locale(_) => 11,
        Prop::Features(_) => 12,
        Prop::Variations(_) => 13,
        Prop::TextWrap(_) => 14,
        Prop::Width(_) => 15,
    }
}

impl SpanArena {
    /// Emits composed [`SpanInput`] intervals for overlapping `events` in `O(K log K)` total time
    /// using one lazily-expired max-heap (keyed by span precedence `idx`) per [`Prop`] kind.
    pub(super) fn emit_composed_heap<'a>(
        &'a self,
        events: &[(usize, usize, usize)],
        cuts: &[usize],
        default_span: &SpanInput<'a>,
        sink: &mut SpanSink<'a, '_>,
    ) {
        let mut heaps: [BinaryHeap<(usize, usize)>; PROP_KINDS] =
            std::array::from_fn(|_| BinaryHeap::new());
        let mut active_mask = 0u16;
        let mut ev_cursor = 0usize;
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            if a >= b {
                continue;
            }
            while ev_cursor < events.len() && events[ev_cursor].0 <= a {
                let (_, e, idx) = events[ev_cursor];
                ev_cursor += 1;
                if e > a {
                    let kind = prop_kind(&self.props[idx].1);
                    heaps[kind].push((idx, e));
                    active_mask |= 1u16 << kind;
                }
            }
            if active_mask == 0 {
                continue;
            }
            let mut cur: Option<SpanInput<'a>> = None;
            let mut fam = None;
            let mut bits = active_mask;
            while bits != 0 {
                let kind = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let heap = &mut heaps[kind];
                while heap.peek().is_some_and(|&(_, e)| e <= a) {
                    heap.pop();
                }
                if let Some(&(idx, _)) = heap.peek() {
                    let slot = cur.get_or_insert_with(|| SpanInput {
                        range: a..b,
                        families: FamilyStack::new(),
                        ..*default_span
                    });
                    self.apply_prop(idx, slot, &mut fam);
                } else {
                    active_mask &= !(1u16 << kind);
                }
            }
            if let Some(cur) = cur {
                self.push_or_merge(cur, fam, default_span, sink);
            }
        }
    }
}
