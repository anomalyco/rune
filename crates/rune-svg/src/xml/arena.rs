//! Flat arena construction and namespace-stack parsing helpers for [`super::XmlDoc`].

use crate::compile::scratch::{cap_string, cap_vec};
use crate::limits::{CompileBudget, SvgError};

use super::scan::{RawAttrBuf, ScanFrame, XmlScanner, XmlToken};
use super::{NodeId, NodeKind, NsKind, SVG_NS, XLINK_NS, XmlAttr, XmlNode};

const UNESCAPED_BIT: u32 = 1 << 31;
pub(super) const MAX_ARENA_LEN: usize = (UNESCAPED_BIT - 1) as usize;

/// Compact offset/length handle into [`super::XmlDoc`]'s `source` (MSB clear) or `unescaped`
/// (MSB set) string arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct XmlStr {
    off: u32,
    len: u32,
}

impl XmlStr {
    const EMPTY: Self = Self { off: 0, len: 0 };
    /// Sentinel for the synthetic root `<svg>` tag in [`super::XmlDoc::parse_fragment`].
    /// Unreachable by interned strings because `intern_str` caps `off + len <= MAX_ARENA_LEN`
    /// for non-empty slices, so `UNESCAPED_BIT | off` is always `< u32::MAX`.
    const SVG_TAG: Self = Self {
        off: u32::MAX,
        len: 3,
    };

    #[inline]
    pub(super) fn resolve<'a>(self, source: &'a str, unescaped: &'a str) -> &'a str {
        if self.len == 0 {
            return "";
        }
        if self == Self::SVG_TAG {
            return "svg";
        }
        let start = (self.off & !UNESCAPED_BIT) as usize;
        let end = start + self.len as usize;
        if self.off & UNESCAPED_BIT != 0 {
            &unescaped[start..end]
        } else {
            &source[start..end]
        }
    }
}

#[derive(Clone, Copy)]
struct OpenElem {
    id: NodeId,
    prefix: XmlStr,
    local: XmlStr,
    ns_base: usize,
}

#[derive(Clone, Copy)]
enum NsPrefix {
    Empty,
    Xlink,
    Src(usize, usize),
}

impl NsPrefix {
    #[inline]
    fn resolve(self, source: &str) -> &str {
        match self {
            Self::Empty => "",
            Self::Xlink => "xlink",
            Self::Src(start, end) => &source[start..end],
        }
    }
}

/// Lifetime-free parser stacks reused across pooled [`super::XmlDoc::parse_into_reused`] calls.
#[derive(Default)]
pub(crate) struct XmlParseScratch {
    frames: Vec<ScanFrame>,
    raw_attrs: RawAttrBuf,
    stack: Vec<OpenElem>,
    ns_stack: Vec<(NsPrefix, NsKind)>,
}

impl XmlParseScratch {
    pub(crate) fn clear(&mut self) {
        self.frames.clear();
        self.raw_attrs.clear();
        self.stack.clear();
        self.ns_stack.clear();
    }

    pub(crate) fn clear_and_cap(&mut self, max_bytes: usize, max_entries: usize) -> bool {
        let kept = cap_vec(&mut self.frames, max_entries)
            | cap_vec(&mut self.raw_attrs.entries, max_entries)
            | cap_string(&mut self.raw_attrs.decoded, max_bytes)
            | cap_vec(&mut self.stack, max_entries)
            | cap_vec(&mut self.ns_stack, max_entries);
        kept > 0
    }

    #[cfg(test)]
    pub(crate) fn test_caps(&self) -> (usize, usize, usize, usize, usize) {
        (
            self.frames.capacity(),
            self.raw_attrs.entries.capacity(),
            self.raw_attrs.decoded.capacity(),
            self.stack.capacity(),
            self.ns_stack.capacity(),
        )
    }

    #[cfg(test)]
    pub(crate) fn test_reserve(&mut self, bytes: usize, entries: usize) {
        self.frames.reserve(entries);
        self.raw_attrs.entries.reserve(entries);
        self.raw_attrs.decoded.reserve(bytes);
        self.stack.reserve(entries);
        self.ns_stack.reserve(entries);
    }

    #[cfg(test)]
    pub(crate) fn test_is_empty(&self) -> bool {
        self.frames.is_empty()
            && self.raw_attrs.entries.is_empty()
            && self.raw_attrs.decoded.is_empty()
            && self.stack.is_empty()
            && self.ns_stack.is_empty()
    }
}

pub(super) fn parse_into_existing(
    source: &str,
    budget: &mut CompileBudget,
    fragment: bool,
    unescaped: &mut String,
    attrs: &mut Vec<XmlAttr>,
    nodes: &mut Vec<XmlNode>,
    scratch: &mut XmlParseScratch,
) -> Result<NodeId, SvgError> {
    let remaining_nodes = budget.max_nodes.saturating_sub(budget.nodes_used);
    let node_cap = if fragment {
        (source.len() / 48)
            .min(remaining_nodes)
            .saturating_add(1)
            .min(64)
    } else if source.is_empty() || remaining_nodes == 0 {
        0
    } else {
        (source.len() / 48).clamp(1, 64).min(remaining_nodes)
    };
    let attr_cap = if remaining_nodes == 0 {
        0
    } else {
        (source.len() / 16).min(128)
    };

    unescaped.clear();
    attrs.clear();
    nodes.clear();
    scratch.clear();
    if attrs.capacity() < attr_cap {
        attrs.reserve(attr_cap);
    }
    if nodes.capacity() < node_cap {
        nodes.reserve(node_cap);
    }
    if scratch.raw_attrs.entries.capacity() < 8 {
        scratch.raw_attrs.entries.reserve(8);
    }
    if scratch.stack.capacity() < 16 {
        scratch.stack.reserve(16);
    }

    let mut scanner = XmlScanner::with_frames(
        source,
        budget.max_bytes,
        std::mem::take(&mut scratch.frames),
    );
    let res = parse_loop(
        source,
        budget,
        fragment,
        &mut scanner,
        unescaped,
        attrs,
        nodes,
        scratch,
    );
    scratch.frames = scanner.into_frames();
    scratch.clear();
    res
}

fn parse_loop<'a>(
    source: &'a str,
    budget: &mut CompileBudget,
    fragment: bool,
    scanner: &mut XmlScanner<'a>,
    unescaped: &mut String,
    attrs: &mut Vec<XmlAttr>,
    nodes: &mut Vec<XmlNode>,
    scratch: &mut XmlParseScratch,
) -> Result<NodeId, SvgError> {
    let (mut root, min_stack) = if fragment {
        nodes.push(XmlNode::new(
            NodeKind::Element {
                ns: NsKind::Svg,
                tag: XmlStr::SVG_TAG,
                attrs_start: 0,
                attrs_len: 0,
            },
            None,
        ));
        scratch.ns_stack.push((NsPrefix::Xlink, NsKind::Xlink));
        scratch.stack.push(OpenElem {
            id: 0,
            prefix: XmlStr::EMPTY,
            local: XmlStr::SVG_TAG,
            ns_base: 0,
        });
        (Some(0), 1)
    } else {
        (None, 0)
    };

    while let Some(tok) = scanner.next_token_pooled(&mut scratch.raw_attrs)? {
        match tok {
            XmlToken::OpenTag {
                prefix,
                local,
                self_closing,
            } => {
                // Check XML container nesting depth (root <svg> is 0; up to max_xml_depth
                // nested open containers inside root, plus leaf self-closing elements inside them).
                let limit = if self_closing {
                    budget.max_xml_depth.saturating_add(1)
                } else {
                    budget.max_xml_depth
                };
                if scratch.stack.len() > limit {
                    return Err(SvgError::new(format!(
                        "SVG exceeds maximum nesting depth of {}",
                        budget.max_xml_depth
                    )));
                }
                budget.charge_nodes(1)?;

                let ns_base = scratch.ns_stack.len();
                for entry in &scratch.raw_attrs.entries {
                    let ap = &source[entry.prefix.0..entry.prefix.1];
                    let al = &source[entry.local.0..entry.local.1];
                    if ap.is_empty() && al == "xmlns" {
                        let val = entry.value(source, &scratch.raw_attrs.decoded);
                        scratch.ns_stack.push((NsPrefix::Empty, classify_ns(val)));
                    } else if ap == "xmlns" {
                        let val = entry.value(source, &scratch.raw_attrs.decoded);
                        scratch
                            .ns_stack
                            .push((NsPrefix::Src(entry.local.0, entry.local.1), classify_ns(val)));
                    }
                }
                let elem_ns = if prefix.is_empty() {
                    lookup_ns(&scratch.ns_stack, source, "").unwrap_or(NsKind::Svg)
                } else {
                    lookup_ns(&scratch.ns_stack, source, prefix).unwrap_or(NsKind::Other)
                };

                let (attrs_start, attrs_len) = resolve_attrs(
                    &scratch.raw_attrs,
                    &scratch.ns_stack,
                    source,
                    unescaped,
                    attrs,
                )?;
                let id = NodeId::try_from(nodes.len())
                    .map_err(|_| SvgError::new("SVG is too large"))?;
                let tag = intern_str(source, unescaped, local)?;
                let parent = scratch.stack.last().map(|e| e.id);
                nodes.push(XmlNode::new(
                    NodeKind::Element {
                        ns: elem_ns,
                        tag,
                        attrs_start,
                        attrs_len,
                    },
                    parent,
                ));
                if let Some(pid) = parent {
                    link_child(nodes, pid, id);
                } else if root.is_none() {
                    root = Some(id);
                } else {
                    return Err(SvgError::new("SVG: multiple root XML elements"));
                }
                if self_closing {
                    scratch.ns_stack.truncate(ns_base);
                } else {
                    let prefix_handle = intern_str(source, unescaped, prefix)?;
                    scratch.stack.push(OpenElem {
                        id,
                        prefix: prefix_handle,
                        local: tag,
                        ns_base,
                    });
                }
            }
            XmlToken::CloseTag { prefix, local } => {
                if scratch.stack.len() <= min_stack {
                    return Err(SvgError::new("SVG: unexpected closing XML tag"));
                }
                let Some(open) = scratch.stack.pop() else {
                    return Err(SvgError::new("SVG: unexpected closing XML tag"));
                };
                if open.prefix.resolve(source, unescaped) != prefix
                    || open.local.resolve(source, unescaped) != local
                {
                    return Err(SvgError::new("SVG: mismatched closing XML tag"));
                }
                scratch.ns_stack.truncate(open.ns_base);
            }
            XmlToken::Text(text) => {
                if let Some(open_id) = scratch.stack.last().map(|e| e.id) {
                    if !text.is_empty() {
                        budget.charge_nodes(1)?;
                        let id = NodeId::try_from(nodes.len())
                            .map_err(|_| SvgError::new("SVG is too large"))?;
                        let handle = intern_str(source, unescaped, &text)?;
                        nodes.push(XmlNode::new(NodeKind::Text(handle), Some(open_id)));
                        link_child(nodes, open_id, id);
                    }
                } else if !text.trim().is_empty() {
                    return Err(SvgError::new("SVG: unexpected text outside root element"));
                }
            }
        }
    }

    if scratch.stack.len() != min_stack {
        return Err(SvgError::new("SVG: unclosed XML element"));
    }
    root.ok_or_else(|| SvgError::new("SVG: empty XML document"))
}

fn intern_str(source: &str, unescaped: &mut String, s: &str) -> Result<XmlStr, SvgError> {
    if s.is_empty() {
        return Ok(XmlStr::EMPTY);
    }
    let base = source.as_ptr().addr();
    let addr = s.as_ptr().addr();
    if let Some(off) = addr.checked_sub(base)
        && off.checked_add(s.len()).is_some_and(|end| end <= source.len())
        && let Ok(off_u32) = u32::try_from(off)
        && let Ok(len_u32) = u32::try_from(s.len())
        && off_u32 < UNESCAPED_BIT
    {
        return Ok(XmlStr {
            off: off_u32,
            len: len_u32,
        });
    }
    let off = unescaped.len();
    let end = off
        .checked_add(s.len())
        .filter(|&n| n <= MAX_ARENA_LEN)
        .ok_or_else(|| SvgError::new("SVG is too large"))?;
    let (Ok(off_u32), Ok(len_u32)) = (u32::try_from(off), u32::try_from(end - off)) else {
        return Err(SvgError::new("SVG is too large"));
    };
    unescaped.push_str(s);
    Ok(XmlStr {
        off: UNESCAPED_BIT | off_u32,
        len: len_u32,
    })
}

fn link_child(nodes: &mut [XmlNode], parent: NodeId, child: NodeId) {
    if let Some(last) = nodes[parent as usize].last_child {
        nodes[last as usize].next_sibling = Some(child);
        nodes[child as usize].prev_sibling = Some(last);
    } else {
        nodes[parent as usize].first_child = Some(child);
    }
    nodes[parent as usize].last_child = Some(child);
}

fn classify_ns(uri: &str) -> NsKind {
    match uri {
        SVG_NS => NsKind::Svg,
        XLINK_NS => NsKind::Xlink,
        "http://www.w3.org/XML/1998/namespace" => NsKind::Xml,
        _ => NsKind::Other,
    }
}

fn lookup_ns(ns_stack: &[(NsPrefix, NsKind)], source: &str, prefix: &str) -> Option<NsKind> {
    ns_stack
        .iter()
        .rev()
        .find(|(p, _)| p.resolve(source) == prefix)
        .map(|(_, k)| *k)
}

fn resolve_attrs(
    raw: &RawAttrBuf,
    ns_stack: &[(NsPrefix, NsKind)],
    source: &str,
    unescaped: &mut String,
    attrs: &mut Vec<XmlAttr>,
) -> Result<(u32, u32), SvgError> {
    let start = attrs.len();
    for entry in &raw.entries {
        let ap = &source[entry.prefix.0..entry.prefix.1];
        let al = &source[entry.local.0..entry.local.1];
        if (ap.is_empty() && al == "xmlns") || ap == "xmlns" {
            continue;
        }
        let ns = if ap.is_empty() {
            NsKind::Svg
        } else if ap == "xml" {
            NsKind::Xml
        } else {
            lookup_ns(ns_stack, source, ap).unwrap_or(NsKind::Other)
        };
        let local = intern_str(source, unescaped, al)?;
        let value = intern_str(source, unescaped, entry.value(source, &raw.decoded))?;
        attrs.push(XmlAttr { ns, local, value });
    }
    let len = attrs.len() - start;
    let (Ok(start_u32), Ok(len_u32)) = (u32::try_from(start), u32::try_from(len)) else {
        return Err(SvgError::new("SVG is too large"));
    };
    Ok((start_u32, len_u32))
}
