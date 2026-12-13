use crate::html::{color::parse_font_color, extract_attr, is_safe_href, parse_style_marks};
use crate::{Mark, MarkRange};

struct ActiveMark {
    mark: Mark,
    start: usize,
}

pub(super) struct TagMarks {
    added_marks: Vec<Mark>,
    suppressed_marks: Vec<Mark>,
}

#[derive(Default)]
pub(super) struct InlineMarks {
    active: Vec<ActiveMark>,
    ranges: Vec<MarkRange>,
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
        tag: &str,
        attrs: &str,
        pos: usize,
        in_pre: usize,
        keep_data_pills: bool,
    ) -> TagMarks {
        let mut to_add = Vec::new();
        let mut to_suppress = Vec::new();
        match tag {
            "b" | "strong" => to_add.push(Mark::Bold),
            "i" | "em" => to_add.push(Mark::Italic),
            "u" | "ins" => to_add.push(Mark::Underline),
            "s" | "del" | "strike" => to_add.push(Mark::Strike),
            "code" if in_pre == 0 => to_add.push(Mark::Code),
            "a" => {
                if let Some(href) = extract_attr(attrs, "href")
                    && is_safe_href(&href)
                {
                    to_add.push(Mark::Link(href.trim().to_owned()));
                }
            }
            "span" => {
                if keep_data_pills
                    && let Some(id) = extract_attr(attrs, "data-pill")
                {
                    to_add.push(Mark::Pill(id));
                }
            }
            "font" => {
                if let Some(c) = extract_attr(attrs, "color").and_then(|v| parse_font_color(&v)) {
                    to_add.push(Mark::Color(c));
                }
            }
            _ => {}
        }
        if let Some(style) = extract_attr(attrs, "style") {
            parse_style_marks(&style, &mut to_add, &mut to_suppress);
            // The element's own style wins over its tag: Google Docs wraps a whole
            // paste in `<b style="font-weight:normal">`.
            to_add.retain(|m| !to_suppress.iter().any(|r| r.same_kind(m)));
        }
        // Keep only the last declaration of each mark kind on the same element (e.g.
        // `<font color="red" style="color:blue">` or `style="color:red; color:blue"`)
        // so closing the element never restores a superseded value.
        let mut k = 0;
        while k < to_add.len() {
            if to_add[k + 1..]
                .iter()
                .any(|later| later.same_kind(&to_add[k]))
            {
                to_add.remove(k);
            } else {
                k += 1;
            }
        }

        let mut added_marks = Vec::new();
        let mut suppressed_marks = Vec::new();

        for rem in to_suppress {
            if let Some(idx) = self.active.iter().position(|a| a.mark.same_kind(&rem)) {
                let popped = self.active.remove(idx);
                if in_pre == 0 && popped.start < pos {
                    self.ranges.push(MarkRange {
                        start: popped.start,
                        end: pos,
                        mark: popped.mark.clone(),
                    });
                }
                suppressed_marks.push(popped.mark);
            }
        }
        for m in to_add {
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
                    suppressed_marks.push(old.mark);
                    self.active.push(ActiveMark {
                        mark: m.clone(),
                        start: pos,
                    });
                    added_marks.push(m);
                }
            } else {
                self.active.push(ActiveMark {
                    mark: m.clone(),
                    start: pos,
                });
                added_marks.push(m);
            }
        }

        TagMarks {
            added_marks,
            suppressed_marks,
        }
    }

    pub(super) fn close(&mut self, tag_marks: TagMarks, pos: usize, in_pre: usize) {
        for m in tag_marks.added_marks.into_iter().rev() {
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
        for sup in tag_marks.suppressed_marks {
            if !self.active.iter().any(|a| a.mark.same_kind(&sup)) {
                self.active.push(ActiveMark {
                    mark: sup,
                    start: pos,
                });
            }
        }
    }

    pub(super) fn finish(mut self, end: usize, in_pre: usize) -> Vec<MarkRange> {
        self.flush(end, in_pre);
        self.ranges
    }
}
