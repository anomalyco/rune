//! What a [`TextEdit`] draws: the display text with any preedit spliced in, and the spans,
//! links, pills and blocks mapped onto it.

use super::*;
use rune_text_types::Span;

struct LineCursor<'a> {
    bytes: &'a [u8],
    byte: usize,
    line: usize,
}

impl<'a> LineCursor<'a> {
    fn new(text: &'a str) -> Self {
        Self { bytes: text.as_bytes(), byte: 0, line: 0 }
    }

    fn line_of_byte(&mut self, byte: usize) -> usize {
        let target = byte.min(self.bytes.len());
        if target >= self.byte {
            self.line += count_newlines(&self.bytes[self.byte..target]);
        } else {
            self.line = count_newlines(&self.bytes[..target]);
        }
        self.byte = target;
        self.line
    }
}

#[inline]
fn is_preedit_continuation(line_start: usize, preedit_range: Option<(usize, usize)>) -> bool {
    preedit_range.is_some_and(|(ps, pe)| ps < line_start && line_start <= pe)
}

#[inline]
fn display_line_model_offset(
    line_start: usize,
    preedit_range: Option<(usize, usize)>,
    preedit_model_start: usize,
    map: &DisplayMap,
) -> usize {
    if is_preedit_continuation(line_start, preedit_range) {
        preedit_model_start
    } else {
        map.display_to_model(line_start)
    }
}

/// Matches `apply_text_and_attr_replace`'s default continuation block on commit.
#[inline]
fn preedit_continuation_block(base: Block) -> Block {
    match base {
        Block::Code => Block::Code,
        _ => Block::Paragraph,
    }
}

impl TextEdit {
    /// Map a model byte range `start..end` (in `self.text`) onto `self.display().0` byte ranges,
    /// shifting or splitting around any active IME `preedit` splice.
    #[doc(hidden)]
    pub fn map_range_to_display(&self, start: usize, end: usize) -> Vec<(u32, u32)> {
        if self.is_masked() || start >= end {
            return Vec::new();
        }
        let s = Self::clamp_char_boundary(&self.text, start);
        let e = Self::clamp_char_boundary(&self.text, end);
        if s >= e {
            return Vec::new();
        }
        if self.has_display_transforms() {
            return self.display_map_cow().map_range(s, e);
        }
        let Some((p, _)) = self.preedit() else {
            return vec![(s as u32, e as u32)];
        };
        let (a, b) = self.range();
        let del_len = b - a;
        let ins_len = p.len();
        if e <= a {
            vec![(s as u32, e as u32)]
        } else if s >= b {
            vec![((s - del_len + ins_len) as u32, (e - del_len + ins_len) as u32)]
        } else {
            // At most the part before the preedit and the part after it.
            let mut out = Vec::with_capacity(2);
            if s < a {
                out.push((s as u32, a as u32));
            }
            if e > b {
                out.push(((a + ins_len) as u32, (e - del_len + ins_len) as u32));
            }
            out
        }
    }

    /// Build the [`Span`]s, strikethrough ranges, [`Link`]s, and per-line [`Block`]s for
    /// `self.display()` so `text_input` renders inline marks, pending IME style, and blocks.
    #[doc(hidden)]
    #[allow(clippy::type_complexity)]
    pub fn rich_display_specs(
        &self,
        base_style: rune_core::tok::TextStyle,
        style: RichStyle,
    ) -> (Vec<Span>, Vec<(u32, u32, Option<Color>)>, Vec<Link>, Vec<Block>) {
        self.rich_display_specs_inner(base_style, style, true, None)
    }

    /// Like [`Self::rich_display_specs`], but returns an empty `Vec<Block>` when every display
    /// line is [`Block::Paragraph`], skipping dense `vec![Block::Paragraph; line_count]`
    /// allocation when callers treat an empty slice as all-paragraph. When `code_ranges` is
    /// `Some`, `Mark::Code` omits its paint-only `Span::bg` overhang and appends merged display
    /// byte ranges so callers can render them as `SpanBox`es instead.
    #[doc(hidden)]
    #[allow(clippy::type_complexity)]
    pub fn rich_display_specs_for_el(
        &self,
        base_style: rune_core::tok::TextStyle,
        style: RichStyle,
        code_ranges: Option<&mut Vec<(u32, u32)>>,
    ) -> (Vec<Span>, Vec<(u32, u32, Option<Color>)>, Vec<Link>, Vec<Block>) {
        self.rich_display_specs_inner(base_style, style, false, code_ranges)
    }

    #[allow(clippy::type_complexity)]
    fn rich_display_specs_inner(
        &self,
        base_style: rune_core::tok::TextStyle,
        style: RichStyle,
        dense_blocks: bool,
        mut code_ranges: Option<&mut Vec<(u32, u32)>>,
    ) -> (Vec<Span>, Vec<(u32, u32, Option<Color>)>, Vec<Link>, Vec<Block>) {
        if self.secure {
            return (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        }
        let has_blocks = !self.blocks.is_empty();
        let has_marks = !self.marks.is_empty();
        let preedit = self.preedit();
        if !has_blocks && !dense_blocks && !has_marks && preedit.is_none() {
            return (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        }
        let has_transforms = self.has_display_transforms();
        let mut spans: Vec<Span> = Vec::new();
        let mut strikes: Vec<(u32, u32, Option<Color>)> = Vec::new();
        let mut links: Vec<Link> = Vec::new();

        // Compute display blocks per `\n`-separated line of `display().0`, and emit block-level
        // spans (`Block::Heading` size/bold and `Block::Code` mono) BEFORE inline marks so inline
        // marks layer cleanly on top. Borrow `&self.text` directly when no transform or preedit is
        // active, and skip building `display()` when neither blocks nor transformed preedit
        // offsets are needed.
        let spliced: String;
        let (disp_text, preedit_range): (&str, Option<(usize, usize)>) =
            if has_blocks || dense_blocks {
                if has_transforms || preedit.is_some() {
                    let (text, pre) = self.display();
                    spliced = text;
                    (&spliced, pre)
                } else {
                    (&self.text, None)
                }
            } else if let Some((p, _)) = preedit {
                if has_transforms {
                    ("", self.display().1)
                } else {
                    let (a, _) = self.range();
                    ("", Some((a, a + p.len())))
                }
            } else {
                ("", None)
            };
        let map = (has_marks || (has_blocks && has_transforms)).then(|| self.display_map_cow());
        let display_blocks = if has_blocks {
            let blocks = self.display_blocks(disp_text, preedit_range, map.as_deref());
            let bold_weight = (base_style.weight + 250.0).clamp(600.0, 900.0);
            let push_block_span =
                |line_idx: usize, start: usize, end: usize, spans: &mut Vec<Span>| {
                    if start >= end {
                        return;
                    }
                    match blocks.get(line_idx).copied().unwrap_or(Block::Paragraph) {
                        Block::Code => spans.push(Span {
                            start: start as u32,
                            end: end as u32,
                            mono: true,
                            color: style.code_fg,
                            ..Span::default()
                        }),
                        blk @ Block::Heading(_) => spans.push(Span {
                            start: start as u32,
                            end: end as u32,
                            weight: Some(bold_weight),
                            size: blk.heading_size(base_style.size),
                            ..Span::default()
                        }),
                        _ => {}
                    }
                };
            let mut line_start = 0usize;
            let mut line_idx = 0usize;
            for (i, b) in disp_text.bytes().enumerate() {
                if b == b'\n' {
                    push_block_span(line_idx, line_start, i, &mut spans);
                    line_start = i + 1;
                    line_idx += 1;
                }
            }
            push_block_span(line_idx, line_start, disp_text.len(), &mut spans);
            if !dense_blocks && blocks.iter().all(|&b| b == Block::Paragraph) {
                Vec::new()
            } else {
                blocks
            }
        } else if dense_blocks {
            vec![Block::Paragraph; 1 + count_newlines(disp_text.as_bytes())]
        } else {
            Vec::new()
        };
        if !has_marks && preedit_range.is_none() {
            return (spans, strikes, links, display_blocks);
        }

        let push_mark_span = |r_start: u32,
                              r_end: u32,
                              mark: &Mark,
                              spans: &mut Vec<Span>,
                              strikes: &mut Vec<(u32, u32, Option<Color>)>,
                              links: &mut Vec<Link>,
                              code_ranges: Option<&mut Vec<(u32, u32)>>| {
            if r_start >= r_end {
                return;
            }
            match mark {
                Mark::Bold => {
                    spans.push(Span {
                        start: r_start,
                        end: r_end,
                        weight: Some((base_style.weight + 250.0).clamp(600.0, 900.0)),
                        ..Span::default()
                    });
                }
                Mark::Italic => {
                    spans.push(Span {
                        start: r_start,
                        end: r_end,
                        italic: true,
                        ..Span::default()
                    });
                }
                Mark::Underline => {
                    spans.push(Span {
                        start: r_start,
                        end: r_end,
                        underline: Some(Color::TRANSPARENT),
                        ..Span::default()
                    });
                }
                Mark::Strike => {
                    strikes.push((r_start, r_end, None));
                }
                Mark::Code => {
                    let (bg, bg_pad) = if let Some(out) = code_ranges {
                        out.push((r_start, r_end));
                        (None, 0.0)
                    } else {
                        (Some(style.code_bg), 2.0)
                    };
                    spans.push(Span {
                        start: r_start,
                        end: r_end,
                        mono: true,
                        color: style.code_fg,
                        bg,
                        bg_pad,
                        ..Span::default()
                    });
                }
                Mark::Color(hex) => {
                    if let Some(c) = rune_core::color::hex(hex) {
                        spans.push(Span {
                            start: r_start,
                            end: r_end,
                            color: Some(c),
                            ..Span::default()
                        });
                    }
                }
                Mark::Link(url) => {
                    spans.push(Span {
                        start: r_start,
                        end: r_end,
                        color: Some(style.link),
                        underline: Some(style.link.alpha(0.65)),
                        ..Span::default()
                    });
                    links.push(Link::new(r_start as usize..r_end as usize, url.clone()));
                }
                // The chip and its colours come from `display_pills`.
                Mark::Pill(_) => {}
            }
        };

        // Emit non-link marks (including `Mark::Color`) before `Mark::Link` so link colour
        // and underline always win over an overlapping `Mark::Color`.
        if has_marks
            && let Some(map) = map.as_deref()
        {
            for m in self.marks.iter().filter(|m| !matches!(m.mark, Mark::Link(_))) {
                Self::for_each_display_range(&self.text, map, m.start, m.end, |ds, de| {
                    push_mark_span(ds, de, &m.mark, &mut spans, &mut strikes, &mut links, code_ranges.as_deref_mut());
                });
            }
            for m in self.marks.iter().filter(|m| matches!(m.mark, Mark::Link(_))) {
                Self::for_each_display_range(&self.text, map, m.start, m.end, |ds, de| {
                    push_mark_span(ds, de, &m.mark, &mut spans, &mut strikes, &mut links, None);
                });
            }
        }

        // If IME preedit is active, style the preedit range with any pending typing style or the
        // marks a replacement inherits (matching `Ime::Commit` when replacing a selection).
        if let Some((ps, pe)) = preedit_range
            && ps < pe
        {
            let ps = ps as u32;
            let pe = pe as u32;
            let (a, b) = self.range();
            let active = if a < b {
                self.typing
                    .at((self.anchor, self.focus))
                    .map_or_else(|| self.replacement_marks(a, b), <[Mark]>::to_vec)
            } else {
                self.active_marks()
            };
            for m in active.iter().filter(|m| !m.is_pill() && !matches!(m, Mark::Link(_))) {
                push_mark_span(ps, pe, m, &mut spans, &mut strikes, &mut links, code_ranges.as_deref_mut());
            }
            for m in active.iter().filter(|m| matches!(m, Mark::Link(_))) {
                push_mark_span(ps, pe, m, &mut spans, &mut strikes, &mut links, None);
            }
        }

        if let Some(ranges) = code_ranges
            && ranges.len() > 1
        {
            ranges.sort_unstable_by_key(|&(s, e)| (s, e));
            ranges.dedup_by(|next, prev| {
                if next.0 <= prev.1 { prev.1 = prev.1.max(next.1); true } else { false }
            });
        }

        (spans, strikes, links, display_blocks)
    }

    /// Map a model byte range `start..end` (in `self.text`) onto `self.display().0` byte ranges
    /// using a pre-fetched `map` from [`Self::display_map_cow`], emitting each merged segment
    /// without rebuilding the map or allocating a temporary `Vec`.
    #[doc(hidden)]
    pub fn for_each_display_range_in(
        &self,
        map: &DisplayMap,
        start: usize,
        end: usize,
        emit: impl FnMut(u32, u32),
    ) {
        if self.is_masked() {
            return;
        }
        Self::for_each_display_range(&self.text, map, start, end, emit);
    }

    fn for_each_display_range(
        text: &str,
        map: &DisplayMap,
        start: usize,
        end: usize,
        mut emit: impl FnMut(u32, u32),
    ) {
        if start >= end {
            return;
        }
        let s = Self::clamp_char_boundary(text, start);
        let e = Self::clamp_char_boundary(text, end);
        if s >= e {
            return;
        }
        if map.is_identity() {
            emit(s as u32, e as u32);
        } else {
            map.for_each_mapped_range(s, e, emit);
        }
    }

    /// Each [`Mark::Pill`]'s byte range in `self.display().0`, with its id.
    #[doc(hidden)]
    pub fn display_pills(&self) -> Vec<(u32, u32, &str)> {
        if self.secure {
            return Vec::new();
        }
        if self.preedit().is_none() && !self.has_display_transforms() {
            let t = &self.text;
            return self
                .marks
                .iter()
                .filter_map(|m| {
                    let id = m.mark.pill_id()?;
                    let s = Self::clamp_char_boundary(t, m.start);
                    let e = Self::clamp_char_boundary(t, m.end);
                    (s < e && e - s == m.end - m.start).then_some((s as u32, e as u32, id))
                })
                .collect();
        }
        let map = self.display_map_cow();
        let t = &self.text;
        self.marks
            .iter()
            .filter_map(|m| {
                let id = m.mark.pill_id()?;
                let s = Self::clamp_char_boundary(t, m.start);
                let e = Self::clamp_char_boundary(t, m.end);
                if s >= e {
                    return None;
                }
                match map.map_range(s, e)[..] {
                    [(ds, de)] if (de - ds) as usize == m.end - m.start => Some((ds, de, id)),
                    _ => None,
                }
            })
            .collect()
    }

    /// Matches `apply_text_and_attr_replace`'s `takes_line_b` rule for the surviving line at `line_a`.
    fn preedit_merged_line(&self, a: usize, b: usize, line_a: usize, line_b: usize) -> usize {
        let takes_line_b = line_a < line_b && {
            let (range_a, range_b) = (self.line_range(line_a), self.line_range(line_b));
            range_a.is_empty() && a == range_a.start && b == range_b.start
        };
        if takes_line_b { line_b } else { line_a }
    }

    fn display_blocks(
        &self,
        disp_text: &str,
        preedit_range: Option<(usize, usize)>,
        map: Option<&DisplayMap>,
    ) -> Vec<Block> {
        let line_count = 1 + count_newlines(disp_text.as_bytes());
        if self.blocks.is_empty() {
            return vec![Block::Paragraph; line_count];
        }
        if self.has_display_transforms() {
            let fallback;
            let map: &DisplayMap = match map {
                Some(m) => m,
                None => {
                    fallback = self.display_map_cow();
                    fallback.as_ref()
                }
            };
            let (a, b) = self.range();
            let pre_merge = preedit_range.map(|_| {
                let line_a = self.line_of_byte(a);
                let line_b = self.line_of_byte(b).max(line_a);
                (line_a, self.preedit_merged_line(a, b, line_a, line_b))
            });
            let mut out = Vec::with_capacity(line_count);
            let mut line_start = 0usize;
            let mut cursor = LineCursor::new(&self.text);
            let block_at = |line_start: usize, cursor: &mut LineCursor<'_>| {
                let m = display_line_model_offset(line_start, preedit_range, a, map);
                let mut ml = cursor.line_of_byte(m);
                if let Some((line_a, merged_line)) = pre_merge
                    && ml == line_a
                {
                    ml = merged_line;
                }
                let blk = self.blocks.get(ml);
                if is_preedit_continuation(line_start, preedit_range) {
                    preedit_continuation_block(blk)
                } else {
                    blk
                }
            };
            for (i, byte) in disp_text.bytes().enumerate() {
                if byte == b'\n' {
                    out.push(block_at(line_start, &mut cursor));
                    line_start = i + 1;
                }
            }
            out.push(block_at(line_start, &mut cursor));
            return out;
        }
        let Some((pre, _)) = self.preedit() else {
            return self.blocks.to_dense(line_count);
        };
        let (a, b) = self.range();
        let line_a = self.line_of_byte(a);
        let line_b = self.line_of_byte(b).max(line_a);
        let model_lines = 1 + count_newlines(self.text.as_bytes());
        let inserted = 1 + count_newlines(pre.as_bytes());
        if line_a >= model_lines || (line_a == line_b && inserted == 1) {
            return self.blocks.to_dense(line_count);
        }
        let base = self.blocks.get(self.preedit_merged_line(a, b, line_a, line_b));
        let cont = preedit_continuation_block(base);
        let suffix_start = (line_b + 1).min(model_lines);
        let mut out = Vec::with_capacity(line_count);
        out.extend((0..line_a).map(|l| self.blocks.get(l)));
        out.push(base);
        out.resize(line_a + inserted, cont);
        out.extend((suffix_start..model_lines).map(|l| self.blocks.get(l)));
        out.resize(line_count, cont);
        out
    }

    /// Remaps committed per-source-line entries onto `self.display().0` paragraphs across active
    /// IME preedit (spanning or inserting newlines) and display transforms (`conceal` /
    /// `replace_range`) without shifting later untouched lines onto wrong indices.
    ///
    /// Returns an empty `Vec` when `items` is empty or the field is secure.
    #[doc(hidden)]
    pub fn remap_lines<T: Copy>(&self, items: &[T], default: T) -> Vec<T> {
        if items.is_empty() || self.secure {
            return Vec::new();
        }
        if self.has_display_transforms() {
            let (disp_text, preedit_range) = self.display();
            let map = self.display_map_cow();
            let pre_model_start = self.range().0;
            let line_count = 1 + count_newlines(disp_text.as_bytes());
            let mut out = Vec::with_capacity(line_count);
            let mut line_start = 0usize;
            let mut cursor = LineCursor::new(&self.text);
            for (i, b) in disp_text.bytes().enumerate() {
                if b == b'\n' {
                    let m = display_line_model_offset(line_start, preedit_range, pre_model_start, &map);
                    let ml = cursor.line_of_byte(m);
                    out.push(items.get(ml).copied().unwrap_or(default));
                    line_start = i + 1;
                }
            }
            let m = display_line_model_offset(line_start, preedit_range, pre_model_start, &map);
            let ml = cursor.line_of_byte(m);
            out.push(items.get(ml).copied().unwrap_or(default));
            return out;
        }
        let Some((pre, _)) = self.preedit() else {
            return items.to_vec();
        };
        let (a, b) = self.range();
        let line_a = self.line_of_byte(a);
        let line_b = self.line_of_byte(b);
        let pre_newlines = count_newlines(pre.as_bytes());
        let removed = line_b.saturating_sub(line_a) + 1;
        let inserted = 1 + pre_newlines;
        if (removed == 1 && inserted == 1) || line_a >= items.len() {
            return items.to_vec();
        }
        let base = items[line_a];
        let suffix_start = line_b + 1;
        let suffix = items.get(suffix_start..).unwrap_or(&[]);
        let mut out = Vec::with_capacity(line_a + inserted + suffix.len());
        out.extend_from_slice(&items[..=line_a]);
        out.resize(line_a + inserted, base);
        out.extend_from_slice(suffix);
        out
    }

    /// Soft-break line indices mapped into `self.display().0` across concealed lines,
    /// multi-line replacements, and active IME preedit.
    #[doc(hidden)]
    pub fn display_soft_breaks(&self) -> Vec<u32> {
        if self.soft_breaks.is_empty() || self.secure {
            return Vec::new();
        }
        let model_lines = 1 + count_newlines(self.text.as_bytes());
        let raw = self.soft_breaks.as_slice();
        let canonical = raw.windows(2).all(|w| w[0] < w[1])
            && raw.iter().all(|&idx| idx > 0 && (idx as usize) < model_lines);
        let soft: std::borrow::Cow<'_, [u32]> = if canonical {
            std::borrow::Cow::Borrowed(raw)
        } else {
            let mut sb: Vec<u32> = raw
                .iter()
                .copied()
                .filter(|&idx| idx > 0 && (idx as usize) < model_lines)
                .collect();
            rune_core::sort::sort_u32(&mut sb);
            sb.dedup();
            std::borrow::Cow::Owned(sb)
        };
        if soft.is_empty() || (!self.has_display_transforms() && self.preedit().is_none()) {
            return soft.into_owned();
        }
        let (disp_text, preedit_range) = self.display();
        let map = self.display_map_cow();
        let mut out = Vec::with_capacity(soft.len());
        let mut line_idx = 0u32;
        let mut cursor = LineCursor::new(&self.text);
        for (i, b) in disp_text.bytes().enumerate() {
            if b == b'\n' {
                line_idx += 1;
                if preedit_range.is_some_and(|(ps, pe)| (ps..pe).contains(&i))
                    || map.replacement_at_display(i).is_some()
                {
                    continue;
                }
                let m_nl = map.display_to_model(i);
                if self.text.as_bytes().get(m_nl) != Some(&b'\n') {
                    continue;
                }
                let ml = cursor.line_of_byte(m_nl + 1);
                if ml > 0
                    && ml < model_lines
                    && u32::try_from(ml).is_ok_and(|n| soft.binary_search(&n).is_ok())
                {
                    out.push(line_idx);
                }
            }
        }
        out
    }

    fn push_visible_slice(&self, out: &mut String, start: usize, end: usize) {
        if start >= end {
            return;
        }
        let transforms = self.active_transforms();
        let mut cur = start;
        let first = transforms.partition_point(|(r, _)| r.end <= start);
        for (r, rep) in &transforms[first..] {
            if r.start >= end {
                break;
            }
            if r.start >= start && r.end <= end {
                if r.start > cur {
                    out.push_str(&self.text[cur..r.start]);
                }
                out.push_str(rep);
                cur = r.end;
            } else if rep.is_empty() {
                if r.start > cur {
                    out.push_str(&self.text[cur..r.start.min(end)]);
                }
                cur = r.end.min(end);
            }
            if cur >= end {
                break;
            }
        }
        if cur < end {
            out.push_str(&self.text[cur..end]);
        }
    }

    /// Whether [`Self::display`] returns a verbatim copy of `self.text` (non-secure, no active
    /// display transforms, and no active IME preedit).
    ///
    /// Always `false` for secure fields (including revealed ones) so secrets stay on the
    /// separately audited owned display path.
    #[inline]
    pub fn is_direct_display(&self) -> bool {
        !self.secure && !self.has_display_transforms() && self.preedit().is_none()
    }

    /// The text to lay out: committed text with any concealed ranges omitted, replacement ranges
    /// substituted, and any preedit spliced in at the caret, plus the byte range of the preedit
    /// within it.
    pub fn display(&self) -> (String, Option<(usize, usize)>) {
        if self.secure {
            return (self.masked_display(), None);
        }
        if !self.has_display_transforms() {
            return match self.preedit() {
                Some((p, _)) => {
                    let (a, b) = self.range();
                    let mut s = String::with_capacity((self.text.len() - (b - a)) + p.len());
                    s.push_str(&self.text[..a]);
                    s.push_str(p);
                    s.push_str(&self.text[b..]);
                    (s, Some((a, a + p.len())))
                }
                None => (self.text.clone(), None),
            };
        }
        match self.preedit() {
            Some((p, _)) => {
                let (a, b) = self.range();
                let mut s = String::with_capacity(self.text.len().saturating_sub(b - a) + p.len());
                self.push_visible_slice(&mut s, 0, a);
                let pre_start = s.len();
                s.push_str(p);
                let pre_end = s.len();
                self.push_visible_slice(&mut s, b, self.text.len());
                (s, Some((pre_start, pre_end)))
            }
            None => (self.display_plain(), None),
        }
    }
}

/// Spliced display string and certified base/display FxHashes for a non-secure, untransformed
/// [`TextEdit`] with an active IME preedit.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreeditDisplay {
    pub text: Box<str>,
    pub base_hash: u64,
    pub display_hash: u64,
    pub at: u32,
    pub removed: u32,
    pub inserted: u32,
}

impl TextEdit {
    /// Builds an exact-capacity spliced display string for a non-secure, untransformed field with
    /// an active IME preedit, computing both committed-base and spliced-display FxHashes in one
    /// pass over the shared 8-byte-aligned prefix and certifying the committed-base hash on `self`.
    #[doc(hidden)]
    pub fn certified_preedit_display(&mut self) -> Option<PreeditDisplay> {
        if self.secure || self.has_display_transforms() {
            return None;
        }
        let (base_len, base_hash, display_hash, at, removed, inserted, text) = {
            let (p, _) = self.preedit()?;
            let (a, b) = self.range();
            let removed_len = b - a;
            let inserted_len = p.len();
            let (Ok(at), Ok(removed), Ok(inserted)) = (
                u32::try_from(a),
                u32::try_from(removed_len),
                u32::try_from(inserted_len),
            ) else {
                return None;
            };
            let base_len = self.text.len();
            let display_len = (base_len - removed_len).checked_add(inserted_len)?;
            let mut s = String::with_capacity(display_len);
            s.push_str(&self.text[..a]);
            s.push_str(p);
            s.push_str(&self.text[b..]);
            debug_assert_eq!(s.len(), display_len);
            debug_assert_eq!(s.capacity(), display_len);
            let prefix_end = a & !7;
            let base_bytes = self.text.as_bytes();
            let prefix_hash = secure::fx_hash_aligned_prefix(&base_bytes[..prefix_end]);
            let (base_hash, display_hash) = secure::fx_hash_pair_from_prefix(
                prefix_hash,
                &base_bytes[prefix_end..],
                base_len,
                &s.as_bytes()[prefix_end..],
                display_len,
            );
            (base_len, base_hash, display_hash, at, removed, inserted, s.into_boxed_str())
        };
        self.content_rev.set_certified_hash(
            self.text.as_ptr().addr(),
            self.text.capacity(),
            base_len,
            base_hash,
        );
        Some(PreeditDisplay {
            text,
            base_hash,
            display_hash,
            at,
            removed,
            inserted,
        })
    }
}
