use std::ops::Range;

use super::KnownTag;
use crate::html::{color::parse_font_color, extract_attr, is_safe_href, parse_style_marks};
use crate::{Mark, MarkRange};

struct ActiveMark {
    mark: Mark,
    start: usize,
}

pub(super) struct TagMarks {
    added: Range<u32>,
    suppressed: Range<u32>,
}

#[derive(Default)]
pub(super) struct InlineMarks {
    active: Vec<ActiveMark>,
    ranges: Vec<MarkRange>,
    to_add: Vec<Mark>,
    to_suppress: Vec<Mark>,
    added_arena: Vec<Mark>,
    suppressed_arena: Vec<Mark>,
}

impl InlineMarks {
    pub(super) fn flush(&mut self, pos: usize, in_pre: usize) {
        if in_pre == 0 {
            for a in &mut self.active {
                if a.start < pos {
                    self.ranges.push(MarkRange {
                        start: a.start,
                        end: pos,
                        mark: a.mark.clone(),
                    });
                }
                a.start = pos;
            }
        } else {
            self.restart(pos);
        }
    }

    pub(super) fn restart(&mut self, pos: usize) {
        for a in &mut self.active {
            a.start = pos;
        }
    }

    pub(super) fn has_active_pill(&self) -> bool {
        self.active.iter().any(|a| a.mark.is_pill())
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

    pub(super) fn open(
        &mut self,
        tag: Option<KnownTag>,
        attrs: &str,
        pos: usize,
        in_pre: usize,
        keep_data_pills: bool,
    ) -> TagMarks {
        self.to_add.clear();
        self.to_suppress.clear();
        let has_attrs = !attrs.trim_ascii().is_empty();
        match tag {
            Some(KnownTag::B | KnownTag::Strong) => self.to_add.push(Mark::Bold),
            Some(KnownTag::I | KnownTag::Em) => self.to_add.push(Mark::Italic),
            Some(KnownTag::U | KnownTag::Ins) => self.to_add.push(Mark::Underline),
            Some(KnownTag::S | KnownTag::Del | KnownTag::Strike) => self.to_add.push(Mark::Strike),
            Some(KnownTag::Code) if in_pre == 0 => self.to_add.push(Mark::Code),
            Some(KnownTag::A) if has_attrs => {
                if let Some(href) = extract_attr(attrs, "href")
                    && is_safe_href(&href)
                {
                    self.to_add.push(Mark::Link(href.trim().to_owned()));
                }
            }
            Some(KnownTag::Span) if has_attrs && keep_data_pills => {
                if let Some(id) = extract_attr(attrs, "data-pill") {
                    self.to_add.push(Mark::Pill(id.into_owned()));
                }
            }
            Some(KnownTag::Font) if has_attrs => {
                if let Some(c) = extract_attr(attrs, "color").and_then(|v| parse_font_color(&v)) {
                    self.to_add.push(Mark::Color(c));
                }
            }
            _ => {}
        }
        if has_attrs && let Some(style) = extract_attr(attrs, "style") {
            parse_style_marks(&style, &mut self.to_add, &mut self.to_suppress);
            // The element's own style wins over its tag: Google Docs wraps a whole
            // paste in `<b style="font-weight:normal">`.
            self.to_add.retain(|m| !self.to_suppress.iter().any(|r| r.same_kind(m)));
        }
        // Keep only the last declaration of each mark kind on the same element (e.g.
        // `<font color="red" style="color:blue">` or `style="color:red; color:blue"`)
        // so closing the element never restores a superseded value.
        let mut k = 0;
        while k < self.to_add.len() {
            if self.to_add[k + 1..]
                .iter()
                .any(|later| later.same_kind(&self.to_add[k]))
            {
                self.to_add.remove(k);
            } else {
                k += 1;
            }
        }

        // `parse.rs` caps nesting at `MAX_DEPTH`, and each frame adds or suppresses at most one
        // entry per `Mark` variant, keeping arena lengths far below `u32::MAX`.
        let added_start = self.added_arena.len() as u32;
        let suppressed_start = self.suppressed_arena.len() as u32;

        for rem in self.to_suppress.drain(..) {
            if let Some(idx) = self.active.iter().position(|a| a.mark.same_kind(&rem)) {
                let popped = self.active.remove(idx);
                if in_pre == 0 && popped.start < pos {
                    self.ranges.push(MarkRange {
                        start: popped.start,
                        end: pos,
                        mark: popped.mark.clone(),
                    });
                }
                self.suppressed_arena.push(popped.mark);
            }
        }
        for m in self.to_add.drain(..) {
            if let Some(idx) = self.active.iter().position(|a| a.mark.same_kind(&m)) {
                if self.active[idx].mark != m {
                    let old = self.active.remove(idx);
                    if in_pre == 0 && old.start < pos {
                        self.ranges.push(MarkRange {
                            start: old.start,
                            end: pos,
                            mark: old.mark.clone(),
                        });
                    }
                    self.suppressed_arena.push(old.mark);
                    self.active.push(ActiveMark {
                        mark: m.clone(),
                        start: pos,
                    });
                    self.added_arena.push(m);
                }
            } else {
                self.active.push(ActiveMark {
                    mark: m.clone(),
                    start: pos,
                });
                self.added_arena.push(m);
            }
        }

        let added_end = self.added_arena.len() as u32;
        let suppressed_end = self.suppressed_arena.len() as u32;
        TagMarks {
            added: added_start..added_end,
            suppressed: suppressed_start..suppressed_end,
        }
    }

    /// Closes a frame returned by [`Self::open`]. Callers must pair `close` in strict LIFO order
    /// with `open` (matching `parse.rs`'s `stack.pop()`).
    pub(super) fn close(&mut self, tag_marks: TagMarks, pos: usize, in_pre: usize) {
        let added_start = tag_marks.added.start as usize;
        let added_end = tag_marks.added.end as usize;
        debug_assert_eq!(added_end, self.added_arena.len());
        if added_start < added_end {
            for m in self.added_arena.drain(added_start..added_end).rev() {
                if let Some(idx) = self.active.iter().rposition(|a| a.mark == m) {
                    let ended = self.active.remove(idx);
                    if in_pre == 0 && ended.start < pos {
                        self.ranges.push(MarkRange {
                            start: ended.start,
                            end: pos,
                            mark: ended.mark,
                        });
                    }
                }
            }
        }
        let sup_start = tag_marks.suppressed.start as usize;
        let sup_end = tag_marks.suppressed.end as usize;
        debug_assert_eq!(sup_end, self.suppressed_arena.len());
        if sup_start < sup_end {
            for sup in self.suppressed_arena.drain(sup_start..sup_end) {
                if !self.active.iter().any(|a| a.mark.same_kind(&sup)) {
                    self.active.push(ActiveMark {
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
