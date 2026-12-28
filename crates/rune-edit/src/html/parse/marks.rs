use std::ops::Range;

use super::KnownTag;
use crate::html::{
    MARK_KIND_COUNT, WhiteSpace, color::parse_font_color, extract_attr, is_safe_href,
    parse_style_marks,
};
use crate::{Mark, MarkRange};

pub(super) const PILL_SLOT: usize = 6;

// Compile-time guard: fails if a new `Mark` variant is added without widening the 8-slot arrays
// and `u8` suppression mask.
const _: fn(&Mark) -> u8 = {
    fn assert_mark_variants(mark: &Mark) -> u8 {
        match mark {
            Mark::Bold => 0,
            Mark::Italic => 1,
            Mark::Underline => 2,
            Mark::Strike => 3,
            Mark::Code => 4,
            Mark::Link(_) => 5,
            Mark::Pill(_) => 6,
            Mark::Color(_) => 7,
        }
    }
    assert_mark_variants
};

const _: () = {
    assert!(MARK_KIND_COUNT == 8);
    assert!(MARK_KIND_COUNT <= u8::BITS as usize);
    assert!(PILL_SLOT < MARK_KIND_COUNT);
};

#[inline]
fn mark_slot(mark: &Mark) -> usize {
    let slot = mark.kind_order() as usize;
    debug_assert!(slot < MARK_KIND_COUNT);
    slot
}

struct ActiveMark {
    mark: Mark,
    start: usize,
}

pub(super) struct TagMarks {
    added: Range<u32>,
    suppressed: Range<u32>,
}

impl TagMarks {
    pub(super) const EMPTY: Self = Self {
        added: 0..0,
        suppressed: 0..0,
    };

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.added.is_empty() && self.suppressed.is_empty()
    }
}

pub(super) struct InlineMarks<'a> {
    active: [Option<ActiveMark>; MARK_KIND_COUNT],
    ranges: Vec<MarkRange>,
    to_add: [Option<Mark>; MARK_KIND_COUNT],
    to_suppress: u8,
    added_arena: &'a mut Vec<Mark>,
    suppressed_arena: &'a mut Vec<(u8, Mark)>,
}

impl<'a> InlineMarks<'a> {
    pub(super) fn new(
        added_arena: &'a mut Vec<Mark>,
        suppressed_arena: &'a mut Vec<(u8, Mark)>,
    ) -> Self {
        Self {
            active: [const { None }; MARK_KIND_COUNT],
            ranges: Vec::new(),
            to_add: [const { None }; MARK_KIND_COUNT],
            to_suppress: 0,
            added_arena,
            suppressed_arena,
        }
    }

    pub(super) fn flush(&mut self, pos: usize, in_pre: usize) {
        if in_pre == 0 {
            for active in self.active.iter_mut().flatten() {
                if active.start < pos {
                    self.ranges.push(MarkRange {
                        start: active.start,
                        end: pos,
                        mark: active.mark.clone(),
                    });
                }
                active.start = pos;
            }
        } else {
            self.restart(pos);
        }
    }

    pub(super) fn restart(&mut self, pos: usize) {
        for active in self.active.iter_mut().flatten() {
            active.start = pos;
        }
    }

    #[inline]
    pub(super) fn has_active_pill(&self) -> bool {
        debug_assert_eq!(Mark::Pill(String::new()).kind_order() as usize, PILL_SLOT);
        self.active[PILL_SLOT].is_some()
    }

    pub(super) fn push_pill(&mut self, start: usize, end: usize, id: String) {
        if start < end {
            self.ranges.push(MarkRange {
                start,
                end,
                mark: Mark::Pill(id),
            });
        }
    }

    /// Opens an element's inline marks and optional CSS whitespace override outside `<pre>`
    /// (`in_pre == 0`).
    pub(super) fn open(
        &mut self,
        tag: Option<KnownTag>,
        attrs: &str,
        pos: usize,
        keep_data_pills: bool,
    ) -> (TagMarks, Option<WhiteSpace>) {
        debug_assert!(self.to_add.iter().all(Option::is_none));
        self.to_suppress = 0;
        let has_attrs = !attrs.trim_ascii().is_empty();
        let tag_mark = match tag {
            Some(KnownTag::B | KnownTag::Strong) => Some(Mark::Bold),
            Some(KnownTag::I | KnownTag::Em) => Some(Mark::Italic),
            Some(KnownTag::U | KnownTag::Ins) => Some(Mark::Underline),
            Some(KnownTag::S | KnownTag::Del | KnownTag::Strike) => Some(Mark::Strike),
            Some(KnownTag::Code) => Some(Mark::Code),
            Some(KnownTag::A) if has_attrs => extract_attr(attrs, "href")
                .filter(|href| is_safe_href(href))
                .map(|href| Mark::Link(href.trim().to_owned())),
            Some(KnownTag::Span) if has_attrs && keep_data_pills => {
                extract_attr(attrs, "data-pill").map(|id| Mark::Pill(id.into_owned()))
            }
            Some(KnownTag::Font) if has_attrs => {
                extract_attr(attrs, "color").and_then(|v| parse_font_color(&v)).map(Mark::Color)
            }
            _ => None,
        };
        let mut had_add = false;
        if let Some(mark) = tag_mark {
            let slot = mark_slot(&mark);
            self.to_add[slot] = Some(mark);
            had_add = true;
        }
        let mut had_style = false;
        let mut white_space = None;
        if has_attrs && let Some(style) = extract_attr(attrs, "style") {
            had_style = true;
            parse_style_marks(&style, &mut self.to_add, &mut self.to_suppress, &mut white_space);
            // The element's own style wins over its tag: Google Docs wraps a whole
            // paste in `<b style="font-weight:normal">`.
            let mut mask = self.to_suppress;
            while mask != 0 {
                let slot = mask.trailing_zeros() as usize;
                self.to_add[slot] = None;
                mask &= mask - 1;
            }
        }
        // WebKit/AppKit HTML export encodes tabs as `<span class="Apple-tab-span">\t</span>`,
        // often placing `span.Apple-tab-span {white-space:pre}` in the stripped `<style>` block.
        if white_space.is_none()
            && has_attrs
            && tag == Some(KnownTag::Span)
            && extract_attr(attrs, "class")
                .is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "Apple-tab-span"))
        {
            white_space = Some(WhiteSpace::Pre);
        }
        if !had_add && !had_style {
            return (TagMarks::EMPTY, white_space);
        }

        // `parse.rs` caps nesting at `MAX_DEPTH`, and each frame adds or suppresses at most one
        // entry per `Mark` variant, keeping arena lengths far below `u32::MAX`.
        let added_start = self.added_arena.len() as u32;
        let suppressed_start = self.suppressed_arena.len() as u32;

        let mut sup_mask = self.to_suppress;
        while sup_mask != 0 {
            let slot = sup_mask.trailing_zeros() as usize;
            sup_mask &= sup_mask - 1;
            if let Some(popped) = self.active[slot].take() {
                if popped.start < pos {
                    self.ranges.push(MarkRange {
                        start: popped.start,
                        end: pos,
                        mark: popped.mark.clone(),
                    });
                }
                self.suppressed_arena.push((slot as u8, popped.mark));
            }
        }
        for (slot, pending) in self.to_add.iter_mut().enumerate() {
            let Some(mark) = pending.take() else {
                continue;
            };
            if self.active[slot].as_ref().is_some_and(|a| a.mark == mark) {
                continue;
            }
            if let Some(old) = self.active[slot].replace(ActiveMark {
                mark: mark.clone(),
                start: pos,
            }) {
                if old.start < pos {
                    self.ranges.push(MarkRange {
                        start: old.start,
                        end: pos,
                        mark: old.mark.clone(),
                    });
                }
                self.suppressed_arena.push((slot as u8, old.mark));
            }
            self.added_arena.push(mark);
        }

        (
            TagMarks {
                added: added_start..self.added_arena.len() as u32,
                suppressed: suppressed_start..self.suppressed_arena.len() as u32,
            },
            white_space,
        )
    }

    /// Closes a frame returned by [`Self::open`]. Callers must pair `close` in strict LIFO order
    /// with `open` (matching `parse.rs`'s `stack.pop()`).
    pub(super) fn close(&mut self, tag_marks: TagMarks, pos: usize, in_pre: usize) {
        let added_start = tag_marks.added.start as usize;
        let added_end = tag_marks.added.end as usize;
        debug_assert_eq!(added_end, self.added_arena.len());
        if added_start < added_end {
            for mark in self.added_arena.drain(added_start..added_end).rev() {
                let slot = mark_slot(&mark);
                if let Some(ended) = self.active[slot].take_if(|a| a.mark == mark)
                    && in_pre == 0
                    && ended.start < pos
                {
                    self.ranges.push(MarkRange {
                        start: ended.start,
                        end: pos,
                        mark: ended.mark,
                    });
                }
            }
        }
        let sup_start = tag_marks.suppressed.start as usize;
        let sup_end = tag_marks.suppressed.end as usize;
        debug_assert_eq!(sup_end, self.suppressed_arena.len());
        if sup_start < sup_end {
            for (slot_u8, sup) in self.suppressed_arena.drain(sup_start..sup_end) {
                let slot = usize::from(slot_u8);
                debug_assert!(slot < MARK_KIND_COUNT);
                if self.active[slot].is_none() {
                    self.active[slot] = Some(ActiveMark {
                        mark: sup,
                        start: pos,
                    });
                }
            }
        }
    }

    pub(super) fn finish(mut self, end: usize, in_pre: usize) -> Vec<MarkRange> {
        self.flush(end, in_pre);
        self.ranges
    }
}
