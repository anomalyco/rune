//! Folds the scene taken at several widths into one HTML body and one stylesheet: merges the
//! trees captured across widths into a single ordered tree, hides elements absent at a given
//! breakpoint with `display:none`, and emits `@media (min-width)` overrides where a wider
//! breakpoint differs. Identical rules share a class.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use super::ExportNode;

/// The rule every exported element starts from: a Rune element is a flex row, positioned, with
/// its border inside its size. A text element (class `t`) holds inline runs (including styled
/// spans nested inside inline links) instead. `img` uses `:where(img)` so its default
/// `display:block` keeps `(0,1,0)` specificity and yields to generated `.a0{display:none}` rules.
#[doc(hidden)] pub const BASE_CSS: &str = "[data-rune-static],[data-rune-static] *{box-sizing:border-box;display:flex;position:relative;margin:0;padding:0;min-width:0;border:0 solid transparent}[data-rune-static] a{color:inherit;text-decoration:none}[data-rune-static] .t *{display:inline;position:static}[data-rune-static] :where(img){display:block}:where([data-rune-static]) img{height:auto}[data-rune-static] svg{display:block;position:absolute;inset:0}";

/// The value a property takes where a width sets nothing, matching `BASE_CSS`.
fn initial(tag: &'static str, prop: &str) -> &'static str {
    match prop {
        "display" if tag == "img" => "block",
        "display" => "flex",
        "position" => "relative",
        "min-width" => "0",
        "border-width" => "0",
        "margin" | "padding" => "0",
        "flex-direction" => "row",
        "flex-wrap" => "nowrap",
        "flex-grow" | "row-gap" | "column-gap" | "border-radius" => "0",
        "flex-shrink" | "opacity" => "1",
        "background" | "box-shadow" | "filter" | "backdrop-filter" | "clip-path" => "none",
        _ => "unset",
    }
}

const RANGE_PREFIX: [char; 6] = ['a', 'b', 'c', 'd', 'e', 'f'];

/// Generates a unique, valid CSS class name for `rule` within breakpoint index `range`.
///
/// Breakpoints `0..6` keep single-letter prefixes `a`..`f` (`a0`, `b0`, ...). Breakpoint `6` and
/// later use `r<base36(range)>_<base36(rule)>` (`r6_0`, `r7_0`, ...), which is disjoint from
/// `a`..`f` and the reserved text class `t`, unambiguous for any `(range, rule)` pair, and
/// preserves creation order under length-then-lexicographic sorting within a breakpoint.
#[doc(hidden)] pub fn class_name(range: usize, rule: usize) -> String {
    match RANGE_PREFIX.get(range) {
        Some(&prefix) => {
            let mut out = String::with_capacity(6);
            out.push(prefix);
            write_base36(&mut out, rule);
            out
        }
        None => {
            let mut out = String::with_capacity(12);
            out.push('r');
            write_base36(&mut out, range);
            out.push('_');
            write_base36(&mut out, rule);
            out
        }
    }
}

struct SourceNode<'a> {
    #[doc(hidden)] pub node: &'a ExportNode,
    children: Vec<SourceNode<'a>>,
}

struct MergedNode<'a> {
    /// Representative node from the narrowest width where this merged element appears.
    rep: &'a ExportNode,
    /// Presence at each requested width index `0..widths.len()`.
    found: Vec<Option<&'a ExportNode>>,
    /// Merged child elements in document order.
    children: Vec<MergedNode<'a>>,
}

struct FlatNode<'a> {
    #[doc(hidden)] pub depth: usize,
    rep: &'a ExportNode,
    found: Vec<Option<&'a ExportNode>>,
}

fn next_attr(s: &str) -> Option<(&str, &str, &str)> {
    let eq = s.find("=\"")?;
    let name = &s[..eq];
    if name.is_empty() || name.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let val_start = eq + 2;
    let val_end = val_start + s[val_start..].find('"')?;
    Some((name, &s[val_start..val_end], &s[val_end + 1..]))
}

fn find_attr<'a>(attrs: &'a str, target: &str) -> Option<&'a str> {
    let mut s = attrs;
    while !s.is_empty() {
        let trimmed = s.trim_start_matches(' ');
        if trimmed.is_empty() {
            break;
        }
        let (name, val, after) = next_attr(trimmed)?;
        if name == target {
            return Some(val);
        }
        s = after;
    }
    None
}

fn strip_attr(attrs: &str, target: &str) -> Option<String> {
    let mut cur = 0;
    while cur < attrs.len() {
        let trimmed = attrs[cur..].trim_start_matches(' ');
        if trimmed.is_empty() {
            break;
        }
        let (name, _, after) = next_attr(trimmed)?;
        let attr_end = attrs.len() - after.len();
        if name == target {
            let mut out = String::with_capacity(attrs.len() - (attr_end - cur));
            out.push_str(&attrs[..cur]);
            out.push_str(&attrs[attr_end..]);
            return Some(out);
        }
        cur = attr_end;
    }
    None
}

fn parse_img_identity_attrs(mut s: &str) -> Option<Vec<(&str, &str)>> {
    let mut out = Vec::new();
    while !s.is_empty() {
        let trimmed = s.trim_start_matches(' ');
        if trimmed.is_empty() {
            break;
        }
        let (name, val, after) = next_attr(trimmed)?;
        if !matches!(name, "width" | "height" | "loading") {
            out.push((name, val));
        }
        s = after;
    }
    Some(out)
}

/// Whether two attribute strings can share a single DOM element across breakpoints.
///
/// For `<img>`, laid-out `width`, `height`, and fold-dependent `loading` may vary across widths
/// while CSS and `srcset`/`sizes` describe the same image element.
fn attrs_compatible(tag: &'static str, a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if tag == "img"
        && let (Some(pa), Some(pb)) = (parse_img_identity_attrs(a), parse_img_identity_attrs(b))
    {
        return pa == pb;
    }
    false
}

fn nodes_compatible(a: &ExportNode, b: &ExportNode) -> bool {
    a.path == b.path
        && a.tag == b.tag
        && a.text == b.text
        && a.inner == b.inner
        && attrs_compatible(a.tag, &a.attrs, &b.attrs)
}

fn push_source<'a>(roots: &mut Vec<SourceNode<'a>>, stack: &mut [SourceNode<'a>], item: SourceNode<'a>) {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(item);
    } else {
        roots.push(item);
    }
}

fn parse_forest(nodes: &[ExportNode]) -> Vec<SourceNode<'_>> {
    let mut roots: Vec<SourceNode<'_>> = Vec::new();
    let mut stack: Vec<SourceNode<'_>> = Vec::new();
    for node in nodes {
        while stack.len() > node.depth
            && let Some(done) = stack.pop()
        {
            push_source(&mut roots, &mut stack, done);
        }
        let item = SourceNode { node, children: Vec::new() };
        if node.tag == "img" {
            push_source(&mut roots, &mut stack, item);
        } else {
            stack.push(item);
        }
    }
    while let Some(done) = stack.pop() {
        push_source(&mut roots, &mut stack, done);
    }
    roots
}

fn new_merged<'a>(src: SourceNode<'a>, k: usize, width_count: usize) -> MergedNode<'a> {
    let make = |node: &'a ExportNode, cap: usize| {
        let mut found = vec![None; width_count];
        found[k] = Some(node);
        MergedNode { rep: node, found, children: Vec::with_capacity(cap) }
    };
    let mut cur = (make(src.node, src.children.len()), src.children.into_iter());
    let mut stack: Vec<(MergedNode<'a>, std::vec::IntoIter<SourceNode<'a>>)> = Vec::new();
    loop {
        if let Some(next_child) = cur.1.next() {
            let cap = next_child.children.len();
            let child_frame = (make(next_child.node, cap), next_child.children.into_iter());
            stack.push(std::mem::replace(&mut cur, child_frame));
        } else if let Some(mut parent) = stack.pop() {
            parent.0.children.push(cur.0);
            cur = parent;
        } else {
            return cur.0;
        }
    }
}

/// Computes the longest monotone matching of compatible siblings between `merged` and `incoming`
/// (Hunt-Szymanski LIS), preserving exact relative DOM and reading order at every breakpoint.
fn lcs_matches<'a>(
    merged: &[MergedNode<'a>],
    incoming: &[SourceNode<'a>],
    k: usize,
) -> Vec<(usize, usize)> {
    if merged.is_empty() || incoming.is_empty() {
        return Vec::new();
    }
    // Store indices in descending order so one incoming node can never chain onto itself in `tails`.
    let mut by_path: HashMap<&'a str, Vec<usize>> = HashMap::with_capacity(merged.len());
    for (i, m) in merged.iter().enumerate().rev() {
        if m.found[k].is_none() {
            by_path.entry(m.rep.path.as_str()).or_default().push(i);
        }
    }

    let mut tails: Vec<usize> = Vec::new();
    let mut tail_links: Vec<usize> = Vec::new();
    let mut links: Vec<(usize, usize, Option<usize>)> = Vec::new();

    for (j, inc) in incoming.iter().enumerate() {
        let Some(indices) = by_path.get(inc.node.path.as_str()) else {
            continue;
        };
        for &i in indices {
            if !nodes_compatible(merged[i].rep, inc.node) {
                continue;
            }
            let pos = tails.partition_point(|&t| t < i);
            let prev = pos.checked_sub(1).map(|p| tail_links[p]);
            let link_idx = links.len();
            links.push((i, j, prev));
            if pos == tails.len() {
                tails.push(i);
                tail_links.push(link_idx);
            } else {
                tails[pos] = i;
                tail_links[pos] = link_idx;
            }
        }
    }

    let mut result = Vec::with_capacity(tails.len());
    let mut cur = tail_links.last().copied();
    while let Some(idx) = cur {
        let (i, j, prev) = links[idx];
        result.push((i, j));
        cur = prev;
    }
    result.reverse();
    result
}

fn merge_children<'a>(
    merged: &mut Vec<MergedNode<'a>>,
    incoming: Vec<SourceNode<'a>>,
    k: usize,
    width_count: usize,
) {
    let mut stack: Vec<(&mut Vec<MergedNode<'a>>, Vec<SourceNode<'a>>)> = vec![(merged, incoming)];
    while let Some((merged, incoming)) = stack.pop() {
        let matches = lcs_matches(merged, &incoming, k);
        let old = std::mem::take(merged);
        let mut out = Vec::with_capacity((old.len() + incoming.len()).saturating_sub(matches.len()));
        let mut pending: Vec<(usize, Vec<SourceNode<'a>>)> = Vec::with_capacity(matches.len());
        let mut old_iter = old.into_iter().enumerate().peekable();
        let mut inc_iter = incoming.into_iter().enumerate().peekable();

        for (mi, ij) in matches {
            while let Some((_, node)) = old_iter.next_if(|item| item.0 < mi) {
                out.push(node);
            }
            while let Some((_, src)) = inc_iter.next_if(|item| item.0 < ij) {
                out.push(new_merged(src, k, width_count));
            }
            if let (Some((_, mut target)), Some((_, src))) = (old_iter.next(), inc_iter.next()) {
                target.found[k] = Some(src.node);
                let slot = out.len();
                out.push(target);
                if !src.children.is_empty() {
                    pending.push((slot, src.children));
                }
            }
        }
        out.extend(old_iter.map(|(_, node)| node));
        out.extend(inc_iter.map(|(_, src)| new_merged(src, k, width_count)));
        *merged = out;

        let mut pending_iter = pending.into_iter().peekable();
        for (idx, node) in merged.iter_mut().enumerate() {
            if let Some((_, inc_children)) = pending_iter.next_if(|item| item.0 == idx) {
                stack.push((&mut node.children, inc_children));
            }
        }
    }
}

fn flatten_merged<'a>(roots: Vec<MergedNode<'a>>) -> Vec<FlatNode<'a>> {
    let mut out = Vec::with_capacity(roots.len());
    let mut stack: Vec<(usize, MergedNode<'a>)> = roots.into_iter().rev().map(|n| (0, n)).collect();
    while let Some((depth, node)) = stack.pop() {
        let children = node.children;
        out.push(FlatNode { depth, rep: node.rep, found: node.found });
        for child in children.into_iter().rev() {
            stack.push((depth + 1, child));
        }
    }
    out
}

fn emit_attrs<'a>(node: &FlatNode<'a>, seen_ids: Option<&mut HashSet<String>>) -> Cow<'a, str> {
    let mut attrs = Cow::Borrowed(node.rep.attrs.as_ref());
    if let Some(seen) = seen_ids {
        let dup_id = find_attr(&attrs, "id").is_some_and(|id| !seen.insert(id.to_owned()));
        if dup_id
            && let Some(stripped) = strip_attr(&attrs, "id")
        {
            attrs = Cow::Owned(stripped);
        }
    }
    if node.rep.tag == "img"
        && find_attr(&attrs, "loading") == Some("lazy")
        && node.found.iter().flatten().any(|n| find_attr(&n.attrs, "loading") != Some("lazy"))
        && let Some(stripped) = strip_attr(&attrs, "loading")
    {
        attrs = Cow::Owned(stripped);
    }
    attrs
}

/// `widths`: the scene at each `(min-width, nodes)`, narrowest first. Returns the merged body
/// across all requested widths and the stylesheet.
#[cfg(any(any(test, feature = "test-helpers"), feature = "devtools"))]
#[doc(hidden)] pub fn page(widths: &[(f32, Vec<ExportNode>)]) -> (String, String) {
    let (body, css, _) = page_with_count(widths);
    (body, css)
}

#[doc(hidden)] pub struct BoundedWriter {
    used: usize,
    limit: Option<usize>,
}

impl BoundedWriter {
    #[inline]
    #[doc(hidden)] pub fn new(base_bytes: usize, limit: Option<usize>) -> Self {
        Self { used: base_bytes, limit }
    }

    #[inline]
    #[doc(hidden)] pub fn remaining(&self) -> Option<usize> {
        self.limit.map(|limit| limit.saturating_sub(self.used))
    }

    #[inline]
    #[doc(hidden)] pub fn would_fit(&self, bytes: usize) -> Result<(), usize> {
        let next = self.used.saturating_add(bytes);
        if let Some(limit) = self.limit
            && next > limit
        {
            return Err(next);
        }
        Ok(())
    }

    #[inline]
    #[doc(hidden)] pub fn reserve(&mut self, bytes: usize) -> Result<(), usize> {
        let next = self.used.saturating_add(bytes);
        if let Some(limit) = self.limit
            && next > limit
        {
            return Err(next);
        }
        self.used = next;
        Ok(())
    }

    #[inline]
    #[doc(hidden)] pub fn push(&mut self, out: &mut String, ch: char) -> Result<(), usize> {
        self.reserve(ch.len_utf8())?;
        out.push(ch);
        Ok(())
    }

    #[inline]
    #[doc(hidden)] pub fn push_str(&mut self, out: &mut String, s: &str) -> Result<(), usize> {
        self.reserve(s.len())?;
        out.push_str(s);
        Ok(())
    }

    #[doc(hidden)] pub fn push_escaped(&mut self, out: &mut String, s: &str) -> Result<(), usize> {
        // Escaping never shrinks `s` (`escaped_len(s) >= s.len()`), so abort in O(1) if even the
        // raw UTF-8 length exceeds the remaining budget.
        self.would_fit(s.len())?;
        let mut last = 0;
        for (i, &b) in s.as_bytes().iter().enumerate() {
            let idx = super::HTML_ESCAPE_LUT[b as usize];
            if idx == 0 {
                continue;
            }
            if i > last {
                self.push_str(out, &s[last..i])?;
            }
            self.push_str(out, super::HTML_ESCAPES[idx as usize])?;
            last = i + 1;
        }
        if last < s.len() {
            self.push_str(out, &s[last..])?;
        }
        Ok(())
    }

    fn push_css_str(&mut self, out: &mut String, s: &str, escape: bool) -> Result<(), usize> {
        if !escape || s.bytes().all(|b| b != b'<' && b != 0 && b != b'\r' && b != b'\n') {
            return self.push_str(out, s);
        }
        for ch in s.chars() {
            match ch {
                '<' => self.push_str(out, "\\3c ")?,
                '\0' | '\r' | '\n' => {}
                _ => self.push(out, ch)?,
            }
        }
        Ok(())
    }
}

fn escaped_css_len(s: &str) -> usize {
    let mut len = 0usize;
    for b in s.bytes() {
        match b {
            b'<' => len += 4,
            0 | b'\r' | b'\n' => {}
            _ => len += 1,
        }
    }
    len
}

const DECL_MAP_THRESHOLD: usize = 8;

/// Formats `props` for one node at one breakpoint into `out`, preserving last-wins semantics when
/// `decls` repeats a property and falling back to [`initial`]. Reuses a SipHash map only when both
/// lists exceed [`DECL_MAP_THRESHOLD`] so small nodes allocate nothing.
fn write_node_decls<'a>(
    out: &mut String,
    tag: &'static str,
    props: &[&'static str],
    decls: &'a [(&'static str, Cow<'static, str>)],
    decl_map: &mut HashMap<&'static str, &'a str>,
) {
    out.clear();
    let use_map = decls.len() > DECL_MAP_THRESHOLD && props.len() > DECL_MAP_THRESHOLD;
    if use_map {
        decl_map.clear();
        for entry in decls {
            decl_map.insert(entry.0, entry.1.as_ref());
        }
    }
    for (idx, &p) in props.iter().enumerate() {
        if idx > 0 {
            out.push(';');
        }
        let found: Option<&'a str> = if use_map {
            decl_map.get(p).copied()
        } else {
            decls.iter().rev().find(|entry| entry.0 == p).map(|entry| entry.1.as_ref())
        };
        out.push_str(p);
        out.push(':');
        out.push_str(found.unwrap_or_else(|| initial(tag, p)));
    }
}

/// Same as [`page`], plus the total number of elements emitted in the merged HTML body.
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn page_with_count(widths: &[(f32, Vec<ExportNode>)]) -> (String, String, usize) {
    match page_with_limit(widths, None, 0, None, false) {
        Ok(res) => res,
        Err(_) => unreachable!("unbounded page serialization cannot exceed limit"),
    }
}

/// Bounded counterpart to [`page_with_count`]: when `max_bytes` is `Some(cap)`, aborts with
/// `Err(running_bytes)` as soon as `base_bytes + css.len() + body.len()` would exceed `cap`,
/// without allocating unbounded CSS or HTML strings first.
#[doc(hidden)] pub fn page_with_limit(
    widths: &[(f32, Vec<ExportNode>)],
    max_bytes: Option<usize>,
    base_bytes: usize,
    root_extra_attr: Option<&str>,
    escape_css: bool,
) -> Result<(String, String, usize), usize> {
    if widths.is_empty() {
        return Ok((String::new(), String::new(), 0));
    }
    let mut min_css_bytes = base_bytes.saturating_add(BASE_CSS.len());
    if let Some(limit) = max_bytes
        && min_css_bytes > limit
    {
        return Err(min_css_bytes);
    }

    let width_count = widths.len();
    let mut roots: Vec<MergedNode<'_>> = Vec::new();
    for (k, (_, nodes)) in widths.iter().enumerate() {
        let forest = parse_forest(nodes);
        if k == 0 {
            roots = forest.into_iter().map(|n| new_merged(n, 0, width_count)).collect();
        } else {
            merge_children(&mut roots, forest, k, width_count);
        }
    }
    let flat = flatten_merged(roots);
    let count = flat.len();

    // Per range: declaration text to interned class ID in `class_names`.
    let mut classes: Vec<HashMap<String, u32>> = vec![HashMap::new(); width_count];
    let mut class_names: Vec<String> = Vec::new();
    // Flat CSR table of assigned class IDs per merged node (`node_class_offs.len() == count + 1`).
    let mut node_class_offs: Vec<usize> = Vec::with_capacity(count + 1);
    node_class_offs.push(0);
    let mut node_class_ids: Vec<u32> = Vec::with_capacity(count);
    let mut props: Vec<&'static str> = Vec::new();
    let mut decl_map: HashMap<&'static str, &str> = HashMap::new();
    let mut decl_buf = String::new();
    let mut last_buf = String::new();
    for node in &flat {
        props.clear();
        for n in node.found.iter().flatten() {
            for (p, _) in &n.decls {
                if !props.contains(p) {
                    props.push(*p);
                }
            }
        }
        if node.found.iter().any(Option::is_none) && !props.contains(&"display") {
            props.push("display");
        }
        let mut has_last = false;
        for (k, n) in node.found.iter().copied().enumerate() {
            let text_str: &str = match n {
                None => "display:none",
                Some(n) => {
                    write_node_decls(&mut decl_buf, node.rep.tag, &props, &n.decls, &mut decl_map);
                    decl_buf.as_str()
                }
            };
            // Only the base width writes a rule that sets nothing.
            if (!has_last || last_buf.as_str() != text_str) && !(k == 0 && text_str.is_empty()) {
                let id = if let Some(&existing) = classes[k].get(text_str) {
                    existing
                } else {
                    let name = class_name(k, classes[k].len());
                    if let Some(limit) = max_bytes {
                        let decl_len = if escape_css {
                            escaped_css_len(text_str)
                        } else {
                            text_str.len()
                        };
                        min_css_bytes = min_css_bytes.saturating_add(3 + name.len() + decl_len);
                        if min_css_bytes > limit {
                            return Err(min_css_bytes);
                        }
                    }
                    let id = u32::try_from(class_names.len())
                        .expect("exported CSS class count exceeds u32::MAX");
                    class_names.push(name);
                    classes[k].insert(text_str.to_owned(), id);
                    id
                };
                node_class_ids.push(id);
            }
            last_buf.clear();
            last_buf.push_str(text_str);
            has_last = true;
        }
        node_class_offs.push(node_class_ids.len());
    }

    let mut writer = BoundedWriter::new(base_bytes, max_bytes);
    let mut css = String::new();
    writer.push_str(&mut css, BASE_CSS)?;
    let mut sorted: Vec<(&str, u32)> = Vec::new();
    for (k, rules) in classes.iter().enumerate() {
        if rules.is_empty() {
            continue;
        }
        // Class IDs grow monotonically with creation order, matching `(name.len(), name)` within
        // each breakpoint range.
        sorted.clear();
        sorted.extend(rules.iter().map(|(decls, &id)| (decls.as_str(), id)));
        rune_core::sort::small_sort_unstable_by(&mut sorted, |a, b| a.1 < b.1);
        if k > 0 {
            decl_buf.clear();
            write!(decl_buf, "@media (min-width:{}px){{", widths[k].0).ok();
            writer.push_str(&mut css, &decl_buf)?;
        }
        for &(decls, id) in &sorted {
            writer.push(&mut css, '.')?;
            writer.push_str(&mut css, &class_names[id as usize])?;
            writer.push(&mut css, '{')?;
            writer.push_css_str(&mut css, decls, escape_css)?;
            writer.push(&mut css, '}')?;
        }
        if k > 0 {
            writer.push(&mut css, '}')?;
        }
    }

    let mut body = String::new();
    let mut open: Vec<&'static str> = Vec::new();
    let mut seen_ids: Option<HashSet<String>> = (width_count > 1).then(HashSet::new);
    let mut scroll_emitted = false;
    for (node_idx, node) in flat.iter().enumerate() {
        let cls = &node_class_ids[node_class_offs[node_idx]..node_class_offs[node_idx + 1]];
        while open.len() > node.depth
            && let Some(tag) = open.pop()
        {
            writer.push_str(&mut body, "</")?;
            writer.push_str(&mut body, tag)?;
            writer.push(&mut body, '>')?;
        }
        writer.push(&mut body, '<')?;
        writer.push_str(&mut body, node.rep.tag)?;
        if node.depth == 0 {
            writer.push_str(&mut body, " data-rune-static")?;
            if !scroll_emitted
                && let Some(extra) = root_extra_attr
            {
                writer.push_str(&mut body, extra)?;
                scroll_emitted = true;
            }
        }
        if node.rep.text || !cls.is_empty() {
            writer.push_str(&mut body, " class=\"")?;
            let mut sep = false;
            if node.rep.text {
                writer.push(&mut body, 't')?;
                sep = true;
            }
            for &id in cls {
                if sep {
                    writer.push(&mut body, ' ')?;
                }
                writer.push_str(&mut body, &class_names[id as usize])?;
                sep = true;
            }
            writer.push(&mut body, '"')?;
        }
        let attrs = emit_attrs(node, seen_ids.as_mut());
        writer.push_str(&mut body, &attrs)?;
        if find_attr(&attrs, "srcset").is_some() {
            write_sizes(&mut writer, &mut body, &mut decl_buf, &node.found, widths)?;
        }
        writer.push(&mut body, '>')?;
        if node.rep.tag == "img" {
            continue;
        }
        writer.push_str(&mut body, &node.rep.inner)?;
        open.push(node.rep.tag);
    }
    while let Some(tag) = open.pop() {
        writer.push_str(&mut body, "</")?;
        writer.push_str(&mut body, tag)?;
        writer.push(&mut body, '>')?;
    }
    Ok((body, css, count))
}

/// An image's `sizes`: the share of the viewport it took at each width, widest first, so the
/// browser picks a `srcset` file for the width it shows at.
fn write_sizes(
    writer: &mut BoundedWriter,
    out: &mut String,
    scratch: &mut String,
    found: &[Option<&ExportNode>],
    widths: &[(f32, Vec<ExportNode>)],
) -> Result<(), usize> {
    let vw = |k: usize| found[k].map(|n| (n.width / widths[k].0 * 100.0).ceil());
    writer.push_str(out, " sizes=\"")?;
    let mut sep = false;
    for k in (1..widths.len()).rev() {
        if let Some(v) = vw(k) {
            if sep {
                writer.push(out, ',')?;
            }
            scratch.clear();
            write!(scratch, "(min-width:{}px) {v}vw", widths[k].0).ok();
            writer.push_str(out, scratch)?;
            sep = true;
        }
    }
    if sep {
        writer.push(out, ',')?;
    }
    scratch.clear();
    write!(scratch, "{}vw\"", vw(0).unwrap_or(100.0)).ok();
    writer.push_str(out, scratch)?;
    Ok(())
}

fn write_base36(out: &mut String, mut n: usize) {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut buf = [0u8; 16];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = DIGITS[n % 36];
        n /= 36;
        if n == 0 {
            break;
        }
    }
    // All bytes in `buf[i..]` are ASCII alphanumerics.
    out.push_str(std::str::from_utf8(&buf[i..]).unwrap_or("0"));
}
