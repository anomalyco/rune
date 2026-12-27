//! Document-scoped Windows UI Automation `StyleId` mapping and `ITextRangeProvider` search helpers
//! (`FindAttribute` and `FindText`), shared across `Role::TextRun` ranges and `long_text` fields.

#![allow(non_upper_case_globals)]

use core::ffi::c_void;
use core::mem::ManuallyDrop;
use core::ptr;

use rune_core::com::{BStr, ComResult};
use rune_win32::Win32::{
    System::Variant::{VARIANT, VT_BOOL, VT_I4},
    UI::Accessibility::{
        StyleId_BulletedList, StyleId_Heading1, StyleId_Normal, StyleId_NumberedList,
        StyleId_Quote, UIA_CultureAttributeId, UIA_IsReadOnlyAttributeId, UIA_StyleIdAttributeId,
        UIA_TEXTATTRIBUTE_ID,
    },
};
use rune_win32::core::BSTR;

use crate::roles::{ListStyle, Role};
use crate::text::{InnerPosition, TextRange, TextRangePropertyValue};
use crate::tree::PASSWORD_MASKING_CHARACTER;
use crate::{NodeId, NodeRef};

use super::text::PlatformRange;
use super::util::locale_lcid;

/// Maps a node (or `TextRun`) within `root_id` to its UIA `StyleId_*` constant by walking
/// enclosing structural ancestors up to `root_id`.
///
/// Heading levels follow `NodeWrapper::heading_level` (0-based `Node::level`, defaulting to 2,
/// clamped to `1..=9`). `ListItem` checks its parent `List` (and itself) for `ListStyle::Numeric`.
pub(super) fn style_id_for_node(node: &NodeRef<'_>, root_id: NodeId) -> i32 {
    let mut cur = Some(*node);
    while let Some(n) = cur {
        match n.role() {
            Role::Heading => {
                let level = n.level().map_or(2, |l| l.saturating_add(1)).clamp(1, 9) as i32;
                return StyleId_Heading1 + level - 1;
            }
            Role::Blockquote => return StyleId_Quote,
            Role::ListItem => {
                let numbered = n.parent().is_some_and(|p| {
                    p.role() == Role::List && p.data().list_style() == Some(ListStyle::Numeric)
                }) || n.data().list_style() == Some(ListStyle::Numeric);
                return if numbered { StyleId_NumberedList } else { StyleId_BulletedList };
            }
            _ => {}
        }
        if n.id() == root_id {
            break;
        }
        cur = n.parent();
    }
    StyleId_Normal
}

pub(super) fn style_id_for_range(range: &TextRange<'_>) -> TextRangePropertyValue<i32> {
    let root_id = range.node().id();
    let mut found: Option<i32> = None;
    let mixed = !range.is_degenerate()
        && range
            .traverse_text(|node, s| {
                if s.is_empty() {
                    return None;
                }
                let cur = style_id_for_node(node, root_id);
            match found {
                Some(prev) if prev != cur => Some(()),
                None => {
                    found = Some(cur);
                    None
                }
                _ => None,
            }
        })
        .is_some();
    if mixed {
        TextRangePropertyValue::Mixed
    } else {
        TextRangePropertyValue::Single(
            found.unwrap_or_else(|| style_id_for_node(range.start().inner_node(), root_id)),
        )
    }
}

#[inline]
fn variant_vt(val: &VARIANT) -> u16 {
    // SAFETY: Every valid COM `[in]` `VARIANT` stores its discriminant `vt` in `Anonymous.Anonymous`.
    unsafe { val.Anonymous.Anonymous.vt }
}

#[inline]
fn variant_i32(val: &VARIANT) -> Option<i32> {
    // SAFETY: `vt == VT_I4` guarantees the `lVal` union member is active.
    (variant_vt(val) == VT_I4).then(|| unsafe { val.Anonymous.Anonymous.Anonymous.lVal })
}

#[inline]
fn variant_bool(val: &VARIANT) -> Option<bool> {
    // SAFETY: `vt == VT_BOOL` guarantees the `boolVal` union member is active.
    (variant_vt(val) == VT_BOOL).then(|| unsafe { val.Anonymous.Anonymous.Anonymous.boolVal != 0 })
}

fn find_matching_attr_span<'a>(
    range: &TextRange<'a>,
    mut pred: impl FnMut(&NodeRef<'a>) -> bool,
    backward: bool,
) -> Option<TextRange<'a>> {
    if range.is_degenerate() {
        return None;
    }
    let root = *range.node();
    let (r_start, r_end) = (range.start, range.end);
    let mut spans: Vec<(InnerPosition<'a>, InnerPosition<'a>)> = Vec::new();
    let mut current: Option<(InnerPosition<'a>, InnerPosition<'a>)> = None;
    range.traverse_text(|run, s| {
        if s.is_empty() {
            return None;
        }
        let lengths = run.data().character_lengths();
        let start_idx = if run.id() == r_start.node.id() {
            r_start.character_index.min(lengths.len())
        } else {
            0
        };
        let end_idx = if run.id() == r_end.node.id() {
            r_end.character_index.min(lengths.len())
        } else {
            lengths.len()
        };
        if start_idx >= end_idx {
            return None;
        }
        if pred(run) {
            let s_pos = InnerPosition { node: *run, character_index: start_idx };
            let e_pos = InnerPosition { node: *run, character_index: end_idx };
            match &mut current {
                Some((_, end)) => *end = e_pos,
                None => current = Some((s_pos, e_pos)),
            }
        } else if let Some(done) = current.take() {
            spans.push(done);
            if !backward {
                return Some(());
            }
        }
        None
    });
    if let Some(done) = current {
        spans.push(done);
    }
    let (start, end) = if backward { spans.pop()? } else { spans.into_iter().next()? };
    Some(TextRange { node: root, start, end })
}

fn fold_with_spans(s: &str) -> (String, Vec<(usize, usize)>) {
    let mut folded = String::with_capacity(s.len());
    let mut spans = Vec::with_capacity(s.len());
    for (start, ch) in s.char_indices() {
        let end = start + ch.len_utf8();
        let before = folded.len();
        match ch {
            'ß' | 'ẞ' => folded.push_str("ss"),
            'İ' => folded.push_str("i\u{0307}"),
            'ı' => folded.push('ı'),
            _ => {
                for uc in ch.to_uppercase() {
                    for lc in uc.to_lowercase() {
                        folded.push(lc);
                    }
                }
            }
        }
        spans.extend(core::iter::repeat_n((start, end), folded.len() - before));
    }
    (folded, spans)
}

/// Finds the first (or last when `backward`) match of `needle` inside `haystack`, returning exact
/// original UTF-8 byte offsets even when case folding changes scalar count or UTF-8 byte length
/// (such as `'İ'` -> `"i\u{0307}"` or `'ß'`/`'ẞ'` -> `"ss"`). Rejects matches that split inside a
/// single expanded character so returned offsets always lie on original `char` boundaries.
fn find_subslice(
    haystack: &str,
    needle: &str,
    backward: bool,
    ignore_case: bool,
) -> Option<(usize, usize)> {
    if haystack.is_empty() || needle.is_empty() {
        return None;
    }
    if !ignore_case {
        let pos = if backward { haystack.rfind(needle) } else { haystack.find(needle) }?;
        return Some((pos, pos + needle.len()));
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
        if nb.len() > hb.len() {
            return None;
        }
        let limit = hb.len() - nb.len();
        let pos = if backward {
            (0..=limit).rev().find(|&i| hb[i..i + nb.len()].eq_ignore_ascii_case(nb))?
        } else {
            (0..=limit).find(|&i| hb[i..i + nb.len()].eq_ignore_ascii_case(nb))?
        };
        return Some((pos, pos + nb.len()));
    }
    let (folded_needle, _) = fold_with_spans(needle);
    if folded_needle.is_empty() {
        return None;
    }
    let (folded, spans) = fold_with_spans(haystack);
    let mut from = 0usize;
    let mut last_match = None;
    while let Some(rel) = folded[from..].find(&folded_needle) {
        let pos = from + rel;
        let end = pos + folded_needle.len();
        let start_ok = pos == 0 || spans[pos - 1] != spans[pos];
        let end_ok = end == folded.len() || spans[end - 1] != spans[end];
        if start_ok && end_ok {
            let orig = (spans[pos].0, spans[end - 1].1);
            if !backward {
                return Some(orig);
            }
            last_match = Some(orig);
        }
        let step = folded[pos..].chars().next().map_or(1, char::len_utf8);
        from = pos + step;
    }
    last_match
}

/// Finds the first (or last when `backward`) `UIA_StyleIdAttributeId` span matching `want` across
/// both `Role::TextRun`s and textless embedded controls inside `[rs, re)`.
///
/// Contiguous matching text runs still merge across empty intermediate runs, while embedded
/// controls inside distinct `Role::Heading` ancestors stay separate so callers can step through
/// adjacent button-wrapped headings (such as collapsed accordion items) one by one.
fn find_doc_style_span<'a>(
    tree: &'a crate::A11yTree,
    root: NodeRef<'a>,
    rs: &super::embedded::ResolvedEp<'a>,
    re: &super::embedded::ResolvedEp<'a>,
    empty_runs: bool,
    want: i32,
    backward: bool,
) -> ComResult<Option<super::text_move::State>> {
    use super::doc_unit::enclosing_heading;
    use super::embedded::{DocEndpoint, ResolvedEp, ep_key, normalize_state};
    use super::embedded_move::{Atom, as_text_ep, make_pos, next_atom};

    let root_id = root.id();
    let (sk, ek) = (ep_key(tree, &root, rs), ep_key(tree, &root, re));
    if sk >= ek {
        return Ok(None);
    }
    let mut cur = match rs {
        ResolvedEp::DocStart(_) => next_atom(tree, &root, root, true),
        ResolvedEp::DocEnd(_) => return Ok(None),
        ResolvedEp::Embedded { child, offset, .. } => {
            if *offset == 0 {
                Some(Atom::Emb(*child))
            } else {
                next_atom(tree, &root, *child, false)
            }
        }
        ResolvedEp::Text(p) => {
            let n = p.inner.node;
            let len = n.data().character_lengths().len();
            if n.id() == root_id {
                next_atom(tree, &root, root, true)
            } else if n.role() == Role::TextRun && p.inner.character_index < len {
                Some(Atom::Run(n, len))
            } else {
                next_atom(tree, &root, n, false)
            }
        }
    };
    let mut current: Option<(DocEndpoint, DocEndpoint, bool, Option<NodeId>)> = None;
    let mut last_done: Option<(DocEndpoint, DocEndpoint)> = None;
    while let Some(atom) = cur {
        let (node, is_emb, seg, stop_after) = match atom {
            Atom::Emb(node) => {
                let mut stop = false;
                if ek.0 == 0 {
                    let np = node.relative_index_path(root_id);
                    if np > ek.1 || (np == ek.1 && ek.2 == 0 && ek.3 == 0) {
                        break;
                    }
                    stop = np == ek.1;
                }
                let s = DocEndpoint::Embedded { child: node.id(), offset: 0 };
                let e = DocEndpoint::Embedded { child: node.id(), offset: 1 };
                (node, true, Some((s, e)), stop)
            }
            Atom::Run(node, len) => {
                let np = if sk.0 == 0 || ek.0 == 0 {
                    node.relative_index_path(root_id)
                } else {
                    Vec::new()
                };
                let start_idx = if sk.0 == 0 && np == sk.1 { sk.2.min(len) } else { 0 };
                let (end_idx, stop) = if ek.0 == 0 {
                    if np > ek.1 {
                        break;
                    } else if np == ek.1 {
                        (ek.2.min(len), true)
                    } else {
                        (len, false)
                    }
                } else {
                    (len, false)
                };
                let seg = (start_idx < end_idx).then(|| {
                    (
                        as_text_ep(make_pos(root, node, start_idx)),
                        as_text_ep(make_pos(root, node, end_idx)),
                    )
                });
                (node, false, seg, stop)
            }
        };
        if let Some((s_ep, e_ep)) = seg {
            if style_id_for_node(&node, root_id) == want {
                let heading = enclosing_heading(&node, root_id).map(|h| h.id());
                let can_merge = current.as_ref().is_some_and(|&(_, _, prev_emb, prev_h)| {
                    (!prev_emb && !is_emb) || prev_h == heading
                });
                if can_merge && let Some(open) = &mut current {
                    open.1 = e_ep;
                    open.2 |= is_emb;
                } else {
                    if let Some((ds, de, _, _)) = current.take() {
                        if !backward {
                            return normalize_state(tree, root_id, ds, de, empty_runs).map(Some);
                        }
                        last_done = Some((ds, de));
                    }
                    current = Some((s_ep, e_ep, is_emb, heading));
                }
            } else if let Some((ds, de, _, _)) = current.take() {
                if !backward {
                    return normalize_state(tree, root_id, ds, de, empty_runs).map(Some);
                }
                last_done = Some((ds, de));
            }
        }
        if stop_after {
            break;
        }
        cur = next_atom(tree, &root, node, false);
    }
    current
        .map(|(s, e, _, _)| (s, e))
        .or(last_done)
        .map(|(s, e)| normalize_state(tree, root_id, s, e, empty_runs))
        .transpose()
}

impl PlatformRange {
    pub(super) fn find_attribute(
        &self,
        id: UIA_TEXTATTRIBUTE_ID,
        value: &VARIANT,
        backward: bool,
    ) -> ComResult<*mut c_void> {
        if let Some(res) = self.read_mixed(|tree, root, start, end, empty_runs, _| {
            if let Some((cid, s, e)) = super::embedded::single_embedded(start, end) {
                let child = super::embedded::resolve_child(tree, root.id(), cid)?;
                let matched = s < e
                    && match id {
                        UIA_IsReadOnlyAttributeId => variant_bool(value) == Some(root.is_read_only()),
                        UIA_StyleIdAttributeId => {
                            variant_i32(value) == Some(style_id_for_node(&child, root.id()))
                        }
                        UIA_CultureAttributeId => variant_i32(value)
                            .is_some_and(|want| locale_lcid(child.language()) == Some(want)),
                        _ => false,
                    };
                let out = if matched { self.clone().into_com().into_raw() } else { ptr::null_mut() };
                return Ok(Ok(out));
            }
            if id == UIA_StyleIdAttributeId {
                let Some(want) = variant_i32(value) else {
                    return Ok(Ok(ptr::null_mut()));
                };
                let rs = super::embedded::resolve_ep(tree, root, start)?;
                let re = super::embedded::resolve_ep(tree, root, end)?;
                let out = match find_doc_style_span(tree, root, &rs, &re, empty_runs, want, backward)? {
                    Some(st) => PlatformRange::new_state(&self.context, st).into_com().into_raw(),
                    None => ptr::null_mut(),
                };
                return Ok(Ok(out));
            }
            if empty_runs {
                return Ok(Ok(ptr::null_mut()));
            }
            Ok(Err(super::embedded::inner_run_range(tree, root, start, end)?.downgrade()))
        }) {
            return match res? {
                Ok(out) => Ok(out),
                Err(weak) => PlatformRange::new_state(&self.context, super::text_move::State::Runs(weak))
                    .find_attribute(id, value, backward),
            };
        }
        if self.is_long() {
            return self.long_read(|_, node, _, start, end| {
                if start >= end {
                    return Ok(ptr::null_mut());
                }
                let matched = match id {
                    UIA_IsReadOnlyAttributeId => variant_bool(value) == Some(node.is_read_only()),
                    UIA_StyleIdAttributeId => {
                        variant_i32(value) == Some(style_id_for_node(&node, node.id()))
                    }
                    UIA_CultureAttributeId => {
                        variant_i32(value).is_some_and(|want| locale_lcid(node.language()) == Some(want))
                    }
                    _ => false,
                };
                Ok(if matched {
                    PlatformRange::new_long(&self.context, node.id(), start, end)
                        .into_com()
                        .into_raw()
                } else {
                    ptr::null_mut()
                })
            });
        }
        if id == UIA_StyleIdAttributeId {
            let Some(want) = variant_i32(value) else {
                return Ok(ptr::null_mut());
            };
            return self.with_tree(|tree| {
                let range = self.upgrade_for_read(tree)?;
                let root = *range.node();
                if matches!(root.role(), Role::Document | Role::RootWebArea) {
                    let rs = super::embedded::ResolvedEp::Text(range.start());
                    let re = super::embedded::ResolvedEp::Text(range.end());
                    let out = match find_doc_style_span(tree, root, &rs, &re, false, want, backward)? {
                        Some(st) => PlatformRange::new_state(&self.context, st).into_com().into_raw(),
                        None => ptr::null_mut(),
                    };
                    return Ok(out);
                }
                let root_id = root.id();
                let found = find_matching_attr_span(
                    &range,
                    |run| style_id_for_node(run, root_id) == want,
                    backward,
                );
                Ok(match found {
                    Some(sub) => PlatformRange::new(&self.context, sub).into_com().into_raw(),
                    None => ptr::null_mut(),
                })
            });
        }
        self.read(|range| {
            let found = match id {
                UIA_IsReadOnlyAttributeId => {
                    let Some(want) = variant_bool(value) else { return Ok(ptr::null_mut()) };
                    (!range.is_degenerate() && range.node().is_read_only() == want)
                        .then_some(range)
                }
                UIA_CultureAttributeId => {
                    let Some(want) = variant_i32(value) else { return Ok(ptr::null_mut()) };
                    let mut cached: Option<(Option<&str>, Option<i32>)> = None;
                    find_matching_attr_span(
                        &range,
                        |run| {
                            let tag = run.language();
                            let lcid = match cached {
                                Some((prev, l)) if prev == tag => l,
                                _ => {
                                    let l = locale_lcid(tag);
                                    cached = Some((tag, l));
                                    l
                                }
                            };
                            lcid == Some(want)
                        },
                        backward,
                    )
                }
                _ => None,
            };
            Ok(match found {
                Some(sub) => PlatformRange::new(&self.context, sub).into_com().into_raw(),
                None => ptr::null_mut(),
            })
        })
    }

    /// # Safety
    /// `raw_text` must be null or a valid COM caller-owned `BSTR` for the duration of this call.
    pub(super) unsafe fn find_text(
        &self,
        raw_text: BSTR,
        backward: bool,
        ignore_case: bool,
    ) -> ComResult<*mut c_void> {
        // SAFETY: Caller guarantees `raw_text` is null or a valid `BSTR`; `ManuallyDrop` ensures
        // we do not free the caller-owned `[in]` `BSTR`.
        let needle = ManuallyDrop::new(unsafe { BStr::from_raw(raw_text) }).to_string_lossy();
        if needle.is_empty() {
            return Ok(ptr::null_mut());
        }
        if let Some(res) = self.read_mixed(|tree, root, start, end, empty_runs, _| {
            if let Some((cid, _, _)) = super::embedded::single_embedded(start, end) {
                super::embedded::resolve_child(tree, root.id(), cid)?;
                return Ok(Ok(ptr::null_mut()));
            }
            if empty_runs {
                return Ok(Ok(ptr::null_mut()));
            }
            Ok(Err(super::embedded::inner_run_range(tree, root, start, end)?.downgrade()))
        }) {
            return match res? {
                Ok(out) => Ok(out),
                // SAFETY: `raw_text` is valid for the duration of `find_text`.
                Err(weak) => unsafe {
                    PlatformRange::new_state(&self.context, super::text_move::State::Runs(weak))
                        .find_text(raw_text, backward, ignore_case)
                },
            };
        }
        if self.is_long() {
            return self.long_read(|text, node, _, start, end| {
                let slice = text.0.get(start..end).unwrap_or_default();
                let (ms, me) = if node.is_password_input() {
                    let masked: String =
                        core::iter::repeat_n(PASSWORD_MASKING_CHARACTER, slice.chars().count())
                            .collect();
                    let Some((bm_s, bm_e)) =
                        find_subslice(&masked, &needle, backward, ignore_case)
                    else {
                        return Ok(ptr::null_mut());
                    };
                    let b_len = PASSWORD_MASKING_CHARACTER.len_utf8();
                    let (cs, ce) = (bm_s / b_len, bm_e / b_len);
                    let mut iter = slice.char_indices().map(|(i, _)| i);
                    let orig_s = iter.nth(cs).unwrap_or(slice.len());
                    let orig_e = if ce == cs {
                        orig_s
                    } else {
                        iter.nth(ce - cs - 1).unwrap_or(slice.len())
                    };
                    (orig_s, orig_e)
                } else {
                    let Some(m) = find_subslice(slice, &needle, backward, ignore_case) else {
                        return Ok(ptr::null_mut());
                    };
                    m
                };
                Ok(
                    PlatformRange::new_long(&self.context, node.id(), start + ms, start + me)
                        .into_com()
                        .into_raw(),
                )
            });
        }
        self.read(|range| {
            if range.is_degenerate() {
                return Ok(ptr::null_mut());
            }
            let root = *range.node();
            let (r_start, r_end) = (range.start, range.end);
            // Mask password fields unconditionally (single-char / repeated-char passwords like "a"
            // or "aaa" return false from `text_runs_need_masking` and must never leak plaintext).
            let is_masked = root.is_password_input();
            let mut buf = String::new();
            let mut char_map: Vec<(usize, NodeRef<'_>, usize)> = Vec::new();
            let mut end_entry: Option<(NodeRef<'_>, usize)> = None;
            range.traverse_text(|run, s| {
                if s.is_empty() {
                    return None;
                }
                let lengths = run.data().character_lengths();
                let start_idx = if run.id() == r_start.node.id() {
                    r_start.character_index.min(lengths.len())
                } else {
                    0
                };
                let end_idx = if run.id() == r_end.node.id() {
                    r_end.character_index.min(lengths.len())
                } else {
                    lengths.len()
                };
                if is_masked {
                    for ci in start_idx..end_idx {
                        char_map.push((buf.len(), *run, ci));
                        buf.push(PASSWORD_MASKING_CHARACTER);
                    }
                } else {
                    let mut byte_in_s = 0usize;
                    let mut ci = start_idx;
                    for &len in &lengths[start_idx..end_idx] {
                        if byte_in_s >= s.len() {
                            break;
                        }
                        char_map.push((buf.len() + byte_in_s, *run, ci));
                        byte_in_s += usize::from(len);
                        ci += 1;
                    }
                    buf.push_str(s);
                }
                end_entry = Some((*run, end_idx));
                None::<()>
            });
            let Some((ms, me)) = find_subslice(&buf, &needle, backward, ignore_case) else {
                return Ok(ptr::null_mut());
            };
            if char_map.is_empty() {
                return Ok(ptr::null_mut());
            }
            let s_slot = char_map
                .binary_search_by_key(&ms, |&(b, _, _)| b)
                .unwrap_or_else(|i| i.saturating_sub(1));
            let (_, s_node, s_ci) = char_map[s_slot];
            let Some((e_node, e_ci)) = (if me >= buf.len() {
                end_entry
            } else {
                match char_map.binary_search_by_key(&me, |&(b, _, _)| b) {
                    Ok(i) => Some((char_map[i].1, char_map[i].2)),
                    Err(i) => char_map.get(i).map(|e| (e.1, e.2)).or(end_entry),
                }
            }) else {
                return Ok(ptr::null_mut());
            };
            let sub = TextRange {
                node: root,
                start: InnerPosition { node: s_node, character_index: s_ci },
                end: InnerPosition { node: e_node, character_index: e_ci },
            };
            Ok(PlatformRange::new(&self.context, sub).into_com().into_raw())
        })
    }
}