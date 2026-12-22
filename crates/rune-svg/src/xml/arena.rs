//! Flat arena construction and namespace-stack parsing helpers for [`super::XmlDoc`].

use crate::limits::{CompileBudget, SvgError};

use super::scan::{RawAttr, XmlScanner, XmlToken};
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

struct OpenElem<'a> {
    id: NodeId,
    prefix: &'a str,
    local: &'a str,
    ns_base: usize,
}

pub(super) struct ParsedArena {
    pub(super) unescaped: String,
    pub(super) attrs: Vec<XmlAttr>,
    pub(super) nodes: Vec<XmlNode>,
    pub(super) root: NodeId,
}

pub(super) fn parse_into(
    source: &str,
    budget: &mut CompileBudget,
    fragment: bool,
) -> Result<ParsedArena, SvgError> {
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

    let mut scanner = XmlScanner::new(source, budget.max_bytes);
    let mut unescaped = String::new();
    let mut attrs: Vec<XmlAttr> = Vec::with_capacity(attr_cap);
    let mut nodes: Vec<XmlNode> = Vec::with_capacity(node_cap);
    let mut raw_attrs: Vec<RawAttr<'_>> = Vec::with_capacity(8);
    let mut stack: Vec<OpenElem<'_>> = Vec::with_capacity(16);
    let mut ns_stack: Vec<(&str, NsKind)> = Vec::new();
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
        ns_stack.push(("xlink", NsKind::Xlink));
        stack.push(OpenElem {
            id: 0,
            prefix: "",
            local: "svg",
            ns_base: 0,
        });
        (Some(0), 1)
    } else {
        (None, 0)
    };

    while let Some(tok) = scanner.next_token(&mut raw_attrs)? {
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
                if stack.len() > limit {
                    return Err(SvgError::new(format!(
                        "SVG exceeds maximum nesting depth of {}",
                        budget.max_xml_depth
                    )));
                }
                budget.charge_nodes(1)?;

                let ns_base = ns_stack.len();
                for a in &raw_attrs {
                    if a.prefix.is_empty() && a.local == "xmlns" {
                        ns_stack.push(("", classify_ns(&a.value)));
                    } else if a.prefix == "xmlns" {
                        ns_stack.push((a.local, classify_ns(&a.value)));
                    }
                }
                let elem_ns = if prefix.is_empty() {
                    lookup_ns(&ns_stack, "").unwrap_or(NsKind::Svg)
                } else {
                    lookup_ns(&ns_stack, prefix).unwrap_or(NsKind::Other)
                };

                let (attrs_start, attrs_len) =
                    resolve_attrs(&raw_attrs, &ns_stack, source, &mut unescaped, &mut attrs)?;
                let id = NodeId::try_from(nodes.len())
                    .map_err(|_| SvgError::new("SVG is too large"))?;
                let tag = intern_str(source, &mut unescaped, local)?;
                let parent = stack.last().map(|e| e.id);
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
                    link_child(&mut nodes, pid, id);
                } else if root.is_none() {
                    root = Some(id);
                } else {
                    return Err(SvgError::new("SVG: multiple root XML elements"));
                }
                if self_closing {
                    ns_stack.truncate(ns_base);
                } else {
                    stack.push(OpenElem {
                        id,
                        prefix,
                        local,
                        ns_base,
                    });
                }
            }
            XmlToken::CloseTag { prefix, local } => {
                if stack.len() <= min_stack {
                    return Err(SvgError::new("SVG: unexpected closing XML tag"));
                }
                let Some(open) = stack.pop() else {
                    return Err(SvgError::new("SVG: unexpected closing XML tag"));
                };
                if open.prefix != prefix || open.local != local {
                    return Err(SvgError::new("SVG: mismatched closing XML tag"));
                }
                ns_stack.truncate(open.ns_base);
            }
            XmlToken::Text(text) => {
                if let Some(open) = stack.last() {
                    if !text.is_empty() {
                        budget.charge_nodes(1)?;
                        let id = NodeId::try_from(nodes.len())
                            .map_err(|_| SvgError::new("SVG is too large"))?;
                        let handle = intern_str(source, &mut unescaped, &text)?;
                        nodes.push(XmlNode::new(NodeKind::Text(handle), Some(open.id)));
                        link_child(&mut nodes, open.id, id);
                    }
                } else if !text.trim().is_empty() {
                    return Err(SvgError::new("SVG: unexpected text outside root element"));
                }
            }
        }
    }

    if stack.len() != min_stack {
        return Err(SvgError::new("SVG: unclosed XML element"));
    }
    let root = root.ok_or_else(|| SvgError::new("SVG: empty XML document"))?;
    Ok(ParsedArena {
        unescaped,
        attrs,
        nodes,
        root,
    })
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

fn lookup_ns(ns_stack: &[(&str, NsKind)], prefix: &str) -> Option<NsKind> {
    ns_stack
        .iter()
        .rev()
        .find(|(p, _)| *p == prefix)
        .map(|(_, k)| *k)
}

fn resolve_attrs(
    raw: &[RawAttr<'_>],
    ns_stack: &[(&str, NsKind)],
    source: &str,
    unescaped: &mut String,
    attrs: &mut Vec<XmlAttr>,
) -> Result<(u32, u32), SvgError> {
    let start = attrs.len();
    for a in raw {
        if (a.prefix.is_empty() && a.local == "xmlns") || a.prefix == "xmlns" {
            continue;
        }
        let ns = if a.prefix.is_empty() {
            NsKind::Svg
        } else if a.prefix == "xml" {
            NsKind::Xml
        } else {
            lookup_ns(ns_stack, a.prefix).unwrap_or(NsKind::Other)
        };
        let local = intern_str(source, unescaped, a.local)?;
        let value = intern_str(source, unescaped, &a.value)?;
        attrs.push(XmlAttr { ns, local, value });
    }
    let len = attrs.len() - start;
    let (Ok(start_u32), Ok(len_u32)) = (u32::try_from(start), u32::try_from(len)) else {
        return Err(SvgError::new("SVG is too large"));
    };
    Ok((start_u32, len_u32))
}
