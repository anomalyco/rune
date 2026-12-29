//! Footnote numbering and end-of-document definition ordering for [`super::super::Dialect::footnotes`].

use std::collections::{HashMap, hash_map::Entry};
use std::hash::BuildHasherDefault;
use std::ops::Range;

use rune_markdown::{Event, Tag, TagEnd};
use rune_motion::Fx;

use super::{MAX_TABLE_COLUMNS, Scope, Tail};

type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<Fx>>;

const SUPERSCRIPT_DIGITS: [char; 10] = ['⁰', '¹', '²', '³', '⁴', '⁵', '⁶', '⁷', '⁸', '⁹'];

/// Fast necessary check for a `[^label]:` footnote definition opener in `src`.
#[inline]
pub(super) fn may_have_footnote_def(src: &str) -> bool {
    src.contains("[^") && src.contains("]:")
}

/// Appends `n` as Unicode superscript decimal digits.
pub(super) fn push_superscript(out: &mut String, mut n: usize) {
    if n == 0 {
        out.push(SUPERSCRIPT_DIGITS[0]);
        return;
    }
    let mut buf = [0u8; 20];
    let mut len = 0;
    while n > 0 {
        buf[len] = (n % 10) as u8;
        n /= 10;
        len += 1;
    }
    for &d in buf[..len].iter().rev() {
        out.push(SUPERSCRIPT_DIGITS[d as usize]);
    }
}

/// 1-based footnote numbers keyed by normalized label.
pub(super) struct FootnoteNumbers(FxMap<String, usize>);

impl FootnoteNumbers {
    /// Returns the 1-based display number assigned to `label`, if defined.
    pub(super) fn get(&self, label: &str) -> Option<usize> {
        let key = rune_markdown::normalize_label(label)?;
        self.0.get(&key).copied()
    }
}

/// One extracted footnote definition and its inner events in source order.
#[derive(Default)]
pub(super) struct FootnoteDef<'a> {
    key: String,
    pub(super) end: usize,
    pub(super) events: Vec<(Event<'a>, Range<usize>)>,
}

/// Partitioned body events and ordered footnote definitions for a document with footnotes.
pub(super) struct FootnotePlan<'a> {
    pub(super) body: Vec<(Event<'a>, Range<usize>)>,
    pub(super) ordered: Vec<FootnoteDef<'a>>,
    pub(super) numbers: FootnoteNumbers,
    pub(super) root_def_starts: Vec<usize>,
    pub(super) orig_tail: Tail,
}

impl FootnotePlan<'_> {
    /// Non-decreasing source byte offset for the trailing footnote rule and list blocks.
    pub(super) fn footer_start(&self, last_body_start: usize, src_len: usize) -> usize {
        self.root_def_starts
            .iter()
            .copied()
            .filter(|&s| s >= last_body_start)
            .min()
            .unwrap_or(src_len)
    }
}

/// Outcome of scanning a collected event stream for footnote definitions.
pub(super) enum Planned<'a> {
    /// No footnote definitions were present; keep the original events and their `made` flags.
    Plain(Vec<(Event<'a>, Range<usize>, bool)>),
    /// At least one footnote definition was lifted to the end of the document.
    Footnotes(FootnotePlan<'a>),
}

/// Lifts every `FootnoteDefinition` out of `raw`, numbering definitions from 1 in order of first
/// reference (body first, then references inside referenced definitions in breadth-first order),
/// followed by any unreferenced definitions in source order. Duplicate labels keep the first
/// definition.
pub(super) fn plan_events<'a>(src: &str, raw: Vec<(Event<'a>, Range<usize>, bool)>) -> Planned<'a> {
    if !raw.iter().any(|(ev, _, _)| matches!(ev, Event::Start(Tag::FootnoteDefinition(_)))) {
        return Planned::Plain(raw);
    }

    let mut body = Vec::with_capacity(raw.len());
    let mut defs: Vec<FootnoteDef<'a>> = Vec::new();
    let mut root_def_starts = Vec::new();
    let mut open_defs: Vec<usize> = Vec::new();
    let mut container_depth = 0usize;
    let mut table_cells: Vec<usize> = Vec::new();
    let mut orig_tail = Tail::None;

    for (ev, range, _) in raw {
        orig_tail = match &ev {
            Event::Start(Tag::Paragraph | Tag::Item) => Tail::Inline(range.start, Scope::Para),
            Event::Start(Tag::Heading { .. }) => Tail::Inline(range.start, Scope::Line),
            Event::Start(Tag::TableCell)
                if !range.is_empty() && table_cells.last().is_none_or(|&c| c < MAX_TABLE_COLUMNS) =>
            {
                Tail::Inline(range.start, Scope::Cell)
            }
            Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock) => Tail::Code,
            Event::Start(Tag::Table(_)) | Event::Rule => Tail::None,
            _ => orig_tail,
        };
        match &ev {
            Event::Start(Tag::Table(_)) => {
                table_cells.push(0);
                container_depth += 1;
            }
            Event::End(TagEnd::Table) => {
                table_cells.pop();
                container_depth = container_depth.saturating_sub(1);
            }
            Event::End(TagEnd::TableHead | TagEnd::TableRow) => {
                if let Some(c) = table_cells.last_mut() {
                    *c = 0;
                }
            }
            Event::End(TagEnd::TableCell) => {
                if let Some(c) = table_cells.last_mut() {
                    *c = c.saturating_add(1);
                }
            }
            Event::Start(Tag::BlockQuote(_) | Tag::List(_) | Tag::Item) => container_depth += 1,
            Event::End(TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::Item) => {
                container_depth = container_depth.saturating_sub(1);
            }
            _ => {}
        }

        match ev {
            Event::Start(Tag::FootnoteDefinition(label)) => {
                let key = rune_markdown::normalize_label(&label).unwrap_or_else(|| label.into_owned());
                if container_depth == 0 && open_defs.is_empty() {
                    let start = src[..range.start].rfind(['\n', '\r']).map_or(0, |i| i + 1);
                    root_def_starts.push(start);
                }
                let slot = defs.len();
                defs.push(FootnoteDef { key, end: range.end, events: Vec::new() });
                open_defs.push(slot);
            }
            Event::End(TagEnd::FootnoteDefinition) => {
                if let Some(slot) = open_defs.pop() {
                    defs[slot].end = defs[slot].end.max(range.end);
                }
            }
            other => {
                if let Some(&slot) = open_defs.last() {
                    defs[slot].events.push((other, range));
                } else {
                    body.push((other, range));
                }
            }
        }
    }

    let mut by_key: FxMap<String, usize> =
        HashMap::with_capacity_and_hasher(defs.len(), BuildHasherDefault::default());
    for (i, d) in defs.iter().enumerate() {
        by_key.entry(d.key.clone()).or_insert(i);
    }

    let mut numbers: FxMap<String, usize> =
        HashMap::with_capacity_and_hasher(by_key.len(), BuildHasherDefault::default());
    let mut order: Vec<usize> = Vec::with_capacity(by_key.len());

    let note_ref = |label: &str, numbers: &mut FxMap<String, usize>, order: &mut Vec<usize>| {
        let Some(key) = rune_markdown::normalize_label(label) else { return };
        let Some(&slot) = by_key.get(&key) else { return };
        if let Entry::Vacant(e) = numbers.entry(key) {
            let num = order.len() + 1;
            e.insert(num);
            order.push(slot);
        }
    };

    for (ev, _) in &body {
        if let Event::FootnoteReference(label) = ev {
            note_ref(label, &mut numbers, &mut order);
        }
    }

    let mut cursor = 0;
    while cursor < order.len() {
        let slot = order[cursor];
        cursor += 1;
        for (ev, _) in &defs[slot].events {
            if let Event::FootnoteReference(label) = ev {
                note_ref(label, &mut numbers, &mut order);
            }
        }
    }

    for (i, d) in defs.iter().enumerate() {
        if by_key.get(&d.key) == Some(&i) && !numbers.contains_key(&d.key) {
            let num = order.len() + 1;
            numbers.insert(d.key.clone(), num);
            order.push(i);
        }
    }

    let ordered = order.into_iter().map(|slot| std::mem::take(&mut defs[slot])).collect();
    Planned::Footnotes(FootnotePlan {
        body,
        ordered,
        numbers: FootnoteNumbers(numbers),
        root_def_starts,
        orig_tail,
    })
}
