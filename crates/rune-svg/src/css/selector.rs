//! Bounded CSS selector parser and matcher against an XML ancestor stack.

use crate::limits::{
    CompileBudget, MAX_CSS_DESCENDANT_COMBINATORS, MAX_CSS_SELECTOR_COMPONENTS, SvgError,
};
use crate::xml::{NodeId, XmlDoc};

/// Combinator linking two compound selectors (`left <comb> right`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Combinator {
    Descendant,
    Child,
    AdjacentSibling,
    GeneralSibling,
}

/// Attribute matcher operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttrOp {
    Present,
    Exact,
    WhitespaceWord,
    DashPrefix,
    Prefix,
    Suffix,
    Substring,
}

/// A single attribute condition `[name op val]`.
#[derive(Clone, Debug)]
pub(crate) struct AttrMatcher {
    pub(crate) name: Box<str>,
    pub(crate) op: AttrOp,
    pub(crate) value: Box<str>,
}

/// A compound selector (no combinators): optional tag + IDs + classes + attributes.
#[derive(Clone, Debug, Default)]
pub(crate) struct CompoundSelector {
    /// `None` matches any element (`*`).
    pub(crate) tag: Option<Box<str>>,
    pub(crate) ids: Vec<Box<str>>,
    pub(crate) classes: Vec<Box<str>>,
    pub(crate) attrs: Vec<AttrMatcher>,
    pub(crate) first_child: bool,
    pub(crate) last_child: bool,
    pub(crate) unsupported: bool,
}

/// A parsed CSS selector stored as compound segments from left to right.
#[derive(Clone, Debug)]
pub(crate) struct Selector {
    pub(crate) parts: Vec<CompoundSelector>,
    /// Length is `parts.len().saturating_sub(1)`: `combinators[i]` connects `parts[i]` -> `parts[i+1]`.
    pub(crate) combinators: Vec<Combinator>,
    /// CSS specificity `(id_count, class_attr_pseudo_count, type_count)`.
    pub(crate) specificity: (u32, u32, u32),
}

/// Pre-extracted case-sensitive identity of the rightmost candidate element, avoiding repeated
/// `XmlDoc` attribute scans across candidate rules.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ElementKey<'a> {
    pub(crate) tag: &'a str,
    pub(crate) id: Option<&'a str>,
    pub(crate) class: Option<&'a str>,
}

impl Selector {
    /// Parses one selector (without top-level commas) enforcing component & descendant combinator caps.
    pub(crate) fn parse(raw: &str) -> Result<Option<Self>, SvgError> {
        let mut s = raw.trim();
        if s.is_empty() {
            return Ok(None);
        }
        let mut parts: Vec<CompoundSelector> = Vec::new();
        let mut combinators: Vec<Combinator> = Vec::new();
        let mut components = 0usize;
        let mut descendants = 0usize;
        let mut spec = (0u32, 0u32, 0u32);

        while !s.is_empty() {
            let (compound, consumed, comp_count, c_spec) = parse_compound(s)?;
            if consumed == 0 {
                return Ok(None);
            }
            components += comp_count;
            if components > MAX_CSS_SELECTOR_COMPONENTS {
                return Err(SvgError::new(format!(
                    "SVG CSS selector exceeds maximum {MAX_CSS_SELECTOR_COMPONENTS} components"
                )));
            }
            spec.0 += c_spec.0;
            spec.1 += c_spec.1;
            spec.2 += c_spec.2;
            parts.push(compound);
            s = &s[consumed..];

            let before_ws = s.len();
            s = s.trim_start();
            if s.is_empty() {
                break;
            }
            let comb = if let Some(rest) = s.strip_prefix('>') {
                s = rest.trim_start();
                Combinator::Child
            } else if let Some(rest) = s.strip_prefix('+') {
                s = rest.trim_start();
                Combinator::AdjacentSibling
            } else if let Some(rest) = s.strip_prefix('~') {
                s = rest.trim_start();
                Combinator::GeneralSibling
            } else if s.len() < before_ws {
                descendants += 1;
                if descendants > MAX_CSS_DESCENDANT_COMBINATORS {
                    return Err(SvgError::new(format!(
                        "SVG CSS selector exceeds maximum {MAX_CSS_DESCENDANT_COMBINATORS} descendant combinators"
                    )));
                }
                Combinator::Descendant
            } else {
                return Ok(None);
            };
            combinators.push(comb);
        }

        if parts.is_empty() || parts.len() != combinators.len() + 1 {
            return Ok(None);
        }
        Ok(Some(Self {
            parts,
            combinators,
            specificity: spec,
        }))
    }

    /// Matches this selector iteratively against `ancestors` (root..=element), reusing `target`'s
    /// pre-extracted `(tag, id, class)` for the rightmost compound and charging `budget`.
    pub(crate) fn matches(
        &self,
        doc: &XmlDoc,
        ancestors: &[NodeId],
        target: ElementKey<'_>,
        budget: &mut CompileBudget,
    ) -> Result<bool, SvgError> {
        let Some(&elem) = ancestors.last() else {
            return Ok(false);
        };
        let last_idx = self.parts.len() - 1;
        budget.charge_css_work(1)?;
        if !matches_compound_with_key(doc, elem, target, &self.parts[last_idx], budget)? {
            return Ok(false);
        }
        if last_idx == 0 {
            return Ok(true);
        }
        let mut stack = SmallMatchStack::with_first((last_idx - 1, ancestors.len() - 1, elem));
        while let Some((p_idx, anc_idx, right_node)) = stack.pop() {
            let comb = self.combinators[p_idx];
            match comb {
                Combinator::Child => {
                    if anc_idx == 0 {
                        continue;
                    }
                    let parent_idx = anc_idx - 1;
                    let parent = ancestors[parent_idx];
                    budget.charge_css_work(1)?;
                    if matches_compound(doc, parent, &self.parts[p_idx], budget)? {
                        if p_idx == 0 {
                            return Ok(true);
                        }
                        stack.push((p_idx - 1, parent_idx, parent));
                    }
                }
                Combinator::Descendant => {
                    let mut idx = anc_idx;
                    while idx > 0 {
                        idx -= 1;
                        let cand = ancestors[idx];
                        budget.charge_css_work(1)?;
                        if matches_compound(doc, cand, &self.parts[p_idx], budget)? {
                            if p_idx == 0 {
                                return Ok(true);
                            }
                            stack.push((p_idx - 1, idx, cand));
                        }
                    }
                }
                Combinator::AdjacentSibling => {
                    if let Some(prev) = prev_element_sibling(doc, right_node, budget)? {
                        budget.charge_css_work(1)?;
                        if matches_compound(doc, prev, &self.parts[p_idx], budget)? {
                            if p_idx == 0 {
                                return Ok(true);
                            }
                            stack.push((p_idx - 1, anc_idx, prev));
                        }
                    }
                }
                Combinator::GeneralSibling => {
                    let mut cur = prev_element_sibling(doc, right_node, budget)?;
                    while let Some(prev) = cur {
                        budget.charge_css_work(1)?;
                        if matches_compound(doc, prev, &self.parts[p_idx], budget)? {
                            if p_idx == 0 {
                                return Ok(true);
                            }
                            stack.push((p_idx - 1, anc_idx, prev));
                        }
                        cur = prev_element_sibling(doc, prev, budget)?;
                    }
                }
            }
        }
        Ok(false)
    }
}

#[inline]
fn matches_compound_with_key(
    doc: &XmlDoc,
    node: NodeId,
    key: ElementKey<'_>,
    c: &CompoundSelector,
    budget: &mut CompileBudget,
) -> Result<bool, SvgError> {
    if c.unsupported {
        return Ok(false);
    }
    if let Some(ref want) = c.tag
        && key.tag != want.as_ref()
    {
        return Ok(false);
    }
    matches_compound_tail(doc, node, key.id, key.class, c, budget)
}

fn matches_compound(
    doc: &XmlDoc,
    node: NodeId,
    c: &CompoundSelector,
    budget: &mut CompileBudget,
) -> Result<bool, SvgError> {
    if c.unsupported {
        return Ok(false);
    }
    let Some((_, tag)) = doc.element_tag(node) else {
        return Ok(false);
    };
    if let Some(ref want) = c.tag
        && tag != want.as_ref()
    {
        return Ok(false);
    }
    let id = if c.ids.is_empty() {
        None
    } else {
        let Some(id) = doc.attr(node, "id") else {
            return Ok(false);
        };
        Some(id)
    };
    let class = if c.classes.is_empty() {
        None
    } else {
        let Some(cls) = doc.attr(node, "class") else {
            return Ok(false);
        };
        Some(cls)
    };
    matches_compound_tail(doc, node, id, class, c, budget)
}

fn matches_compound_tail(
    doc: &XmlDoc,
    node: NodeId,
    id: Option<&str>,
    class: Option<&str>,
    c: &CompoundSelector,
    budget: &mut CompileBudget,
) -> Result<bool, SvgError> {
    if !c.ids.is_empty() && !id.is_some_and(|v| c.ids.iter().all(|want| v == want.as_ref())) {
        return Ok(false);
    }
    if !c.classes.is_empty() {
        let Some(cls) = class else {
            return Ok(false);
        };
        for want in &c.classes {
            if !cls.split_ascii_whitespace().any(|w| w == want.as_ref()) {
                return Ok(false);
            }
        }
    }
    for m in &c.attrs {
        let Some(val) = doc.attr(node, &m.name) else {
            return Ok(false);
        };
        let ok = match m.op {
            AttrOp::Present => true,
            AttrOp::Exact => val == m.value.as_ref(),
            AttrOp::WhitespaceWord => val.split_ascii_whitespace().any(|w| w == m.value.as_ref()),
            AttrOp::DashPrefix => {
                val == m.value.as_ref()
                    || (val.starts_with(m.value.as_ref())
                        && val.as_bytes().get(m.value.len()) == Some(&b'-'))
            }
            AttrOp::Prefix => !m.value.is_empty() && val.starts_with(m.value.as_ref()),
            AttrOp::Suffix => !m.value.is_empty() && val.ends_with(m.value.as_ref()),
            AttrOp::Substring => !m.value.is_empty() && val.contains(m.value.as_ref()),
        };
        if !ok {
            return Ok(false);
        }
    }
    if c.first_child && prev_element_sibling(doc, node, budget)?.is_some() {
        return Ok(false);
    }
    if c.last_child && next_element_sibling(doc, node, budget)?.is_some() {
        return Ok(false);
    }
    Ok(true)
}

fn prev_element_sibling(
    doc: &XmlDoc,
    node: NodeId,
    budget: &mut CompileBudget,
) -> Result<Option<NodeId>, SvgError> {
    let mut cur = doc.node(node).prev_sibling;
    while let Some(c) = cur {
        budget.charge_css_work(1)?;
        if doc.element_tag(c).is_some() {
            return Ok(Some(c));
        }
        cur = doc.node(c).prev_sibling;
    }
    Ok(None)
}

fn next_element_sibling(
    doc: &XmlDoc,
    node: NodeId,
    budget: &mut CompileBudget,
) -> Result<Option<NodeId>, SvgError> {
    let mut cur = doc.node(node).next_sibling;
    while let Some(c) = cur {
        budget.charge_css_work(1)?;
        if doc.element_tag(c).is_some() {
            return Ok(Some(c));
        }
        cur = doc.node(c).next_sibling;
    }
    Ok(None)
}

fn parse_compound(s: &str) -> Result<(CompoundSelector, usize, usize, (u32, u32, u32)), SvgError> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut out = CompoundSelector::default();
    let mut comps = 0usize;
    let mut spec = (0u32, 0u32, 0u32);

    // Optional leading type selector or `*`.
    if bytes.get(i) == Some(&b'*') {
        i += 1;
        comps += 1;
    } else if bytes.get(i).is_some_and(|&c| is_ident_start(c)) {
        let start = i;
        while i < bytes.len() && is_ident_char(bytes[i]) {
            i += 1;
        }
        out.tag = Some(s[start..i].into());
        comps += 1;
        spec.2 += 1;
    }

    while i < bytes.len() {
        match bytes[i] {
            b'#' => {
                i += 1;
                let start = i;
                while i < bytes.len() && is_ident_char(bytes[i]) {
                    i += 1;
                }
                if i == start {
                    return Ok((out, 0, 0, spec));
                }
                out.ids.push(s[start..i].into());
                comps += 1;
                spec.0 += 1;
            }
            b'.' => {
                i += 1;
                let start = i;
                while i < bytes.len() && is_ident_char(bytes[i]) {
                    i += 1;
                }
                if i == start {
                    return Ok((out, 0, 0, spec));
                }
                out.classes.push(s[start..i].into());
                comps += 1;
                spec.1 += 1;
            }
            b'[' => {
                let Some(close) = s[i + 1..].find(']') else {
                    return Ok((out, 0, 0, spec));
                };
                let body = s[i + 1..i + 1 + close].trim();
                if let Some(m) = parse_attr_matcher(body) {
                    out.attrs.push(m);
                    comps += 1;
                    spec.1 += 1;
                } else {
                    out.unsupported = true;
                }
                i += close + 2;
            }
            b':' => {
                i += 1;
                let is_pseudo_el = bytes.get(i) == Some(&b':');
                if is_pseudo_el {
                    i += 1;
                }
                let start = i;
                while i < bytes.len() && is_ident_char(bytes[i]) {
                    i += 1;
                }
                let name = &s[start..i];
                if bytes.get(i) == Some(&b'(') {
                    if let Some(close) = s[i + 1..].find(')') {
                        i += close + 2;
                    } else {
                        return Ok((out, 0, 0, spec));
                    }
                    out.unsupported = true;
                } else if !is_pseudo_el && name.eq_ignore_ascii_case("first-child") {
                    out.first_child = true;
                } else if !is_pseudo_el && name.eq_ignore_ascii_case("last-child") {
                    out.last_child = true;
                } else {
                    out.unsupported = true;
                }
                comps += 1;
                spec.1 += 1;
            }
            _ => break,
        }
    }
    Ok((out, i, comps, spec))
}

fn parse_attr_matcher(body: &str) -> Option<AttrMatcher> {
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() && is_ident_char(bytes[i]) {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    let name = body[..i].into();
    let rest = body[i..].trim_start();
    if rest.is_empty() {
        return Some(AttrMatcher {
            name,
            op: AttrOp::Present,
            value: "".into(),
        });
    }
    let (op, after) = if let Some(r) = rest.strip_prefix("~=") {
        (AttrOp::WhitespaceWord, r)
    } else if let Some(r) = rest.strip_prefix("|=") {
        (AttrOp::DashPrefix, r)
    } else if let Some(r) = rest.strip_prefix("^=") {
        (AttrOp::Prefix, r)
    } else if let Some(r) = rest.strip_prefix("$=") {
        (AttrOp::Suffix, r)
    } else if let Some(r) = rest.strip_prefix("*=") {
        (AttrOp::Substring, r)
    } else {
        let r = rest.strip_prefix('=')?;
        (AttrOp::Exact, r)
    };
    let v = after.trim();
    let unquoted = v
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .or_else(|| v.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
        .unwrap_or(v);
    Some(AttrMatcher {
        name,
        op,
        value: unquoted.into(),
    })
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'-' || b >= 0x80
}

#[inline]
fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b >= 0x80
}

const INLINE_MATCH_STACK: usize = 16;

type MatchFrame = (usize, usize, NodeId);

struct SmallMatchStack {
    inline: [MatchFrame; INLINE_MATCH_STACK],
    len: usize,
    overflow: Vec<MatchFrame>,
}

impl SmallMatchStack {
    #[inline]
    fn with_first(first: MatchFrame) -> Self {
        let mut inline = [(0, 0, 0); INLINE_MATCH_STACK];
        inline[0] = first;
        Self {
            inline,
            len: 1,
            overflow: Vec::new(),
        }
    }

    #[inline]
    fn push(&mut self, frame: MatchFrame) {
        if self.overflow.is_empty() && self.len < INLINE_MATCH_STACK {
            self.inline[self.len] = frame;
            self.len += 1;
        } else {
            self.overflow.push(frame);
        }
    }

    #[inline]
    fn pop(&mut self) -> Option<MatchFrame> {
        if let Some(frame) = self.overflow.pop() {
            return Some(frame);
        }
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(self.inline[self.len])
    }
}