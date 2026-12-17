//! The accessibility tree as JSON, nested as a reader walks it: for `--tree`, tests and
//! goldens. Bounds are in window points, transforms applied; names follow AccessKit's rules
//! (a label, a label's value, or a button's text inside).

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
use rune_a11y::{Action, NodeId, Toggled, TreeUpdate};
use rune_a11y::{Node, Role};
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
use rune_json::{Value, json};

use crate::runtime::{HashMap, HashSet};

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub const ACTIONS: [(Action, &str); 17] = [
    (Action::Click, "click"), (Action::Focus, "focus"), (Action::ShowContextMenu, "context-menu"),
    (Action::CustomAction, "custom-action"),
    (Action::Expand, "expand"), (Action::Collapse, "collapse"), (Action::Increment, "increment"),
    (Action::Decrement, "decrement"), (Action::SetValue, "set-value"), (Action::ReplaceSelectedText, "replace-selected-text"),
    (Action::SetTextSelection, "set-text-selection"), (Action::ScrollIntoView, "scroll-into-view"), (Action::ScrollUp, "scroll-up"),
    (Action::ScrollDown, "scroll-down"), (Action::ScrollLeft, "scroll-left"), (Action::ScrollRight, "scroll-right"),
    (Action::SetScrollOffset, "set-scroll-offset"),
];

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn r1(v: f64) -> f64 { (v * 10.0).round() / 10.0 }

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
struct Tree<'a> {
    nodes: HashMap<u64, &'a Node>,
    focus: NodeId,
    /// Leave out each text field's runs (their characters' geometry): goldens read the field.
    runs: bool,
    /// AccessKit node IDs whose sensitive text fields must be stripped for untrusted inspect/trace
    /// output (live OS screen-reader trees stay untouched).
    secure: Option<&'a HashSet<u64>>,
}

/// `update` (a whole tree) as nested JSON from its root.
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn json(update: &TreeUpdate, runs: bool) -> Value {
    json_inner(update, runs, None)
}

/// `update` as nested JSON for inspect/trace output, stripping sensitive text fields
/// (`name`, `value`, `description`, `placeholder`, `url`, `selection`, `chars`) on every node
/// in `secure` and its descendants while leaving live OS screen-reader trees untouched.
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn json_redacted(update: &TreeUpdate, runs: bool, secure: &HashSet<u64>) -> serde_json::Value {
    // Transitional B15 seam for parallel `PR-A8` (`trace/tree.rs`); unwrap in `DEP-18 PR-final`.
    rune_to_serde(&json_inner(update, runs, Some(secure)))
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn rune_to_serde(root: &Value) -> serde_json::Value {
    enum Frame<'a> {
        Array {
            iter: std::slice::Iter<'a, Value>,
            items: Vec<serde_json::Value>,
        },
        Object {
            iter: std::slice::Iter<'a, (String, Value)>,
            map: serde_json::Map<String, serde_json::Value>,
            key: &'a str,
        },
    }

    let mut stack: Vec<Frame<'_>> = Vec::new();
    let mut current = root;
    loop {
        let mut produced = match current {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => serde_json::Value::Bool(*b),
            Value::Int(n) => serde_json::Value::Number(serde_json::Number::from(*n)),
            Value::Uint(n) => serde_json::Value::Number(serde_json::Number::from(*n)),
            Value::Float(f) => serde_json::Number::from_f64(*f)
                .map_or(serde_json::Value::Null, serde_json::Value::Number),
            Value::String(s) => serde_json::Value::String(s.clone()),
            Value::Array(items) => {
                let mut iter = items.iter();
                if let Some(first) = iter.next() {
                    stack.push(Frame::Array { iter, items: Vec::with_capacity(items.len()) });
                    current = first;
                    continue;
                }
                serde_json::Value::Array(Vec::new())
            }
            Value::Object(entries) => {
                let mut iter = entries.iter();
                if let Some((key, first)) = iter.next() {
                    stack.push(Frame::Object {
                        iter,
                        map: serde_json::Map::with_capacity(entries.len()),
                        key: key.as_str(),
                    });
                    current = first;
                    continue;
                }
                serde_json::Value::Object(serde_json::Map::new())
            }
        };

        loop {
            match stack.pop() {
                None => return produced,
                Some(Frame::Array { mut iter, mut items }) => {
                    items.push(produced);
                    if let Some(next) = iter.next() {
                        stack.push(Frame::Array { iter, items });
                        current = next;
                        break;
                    }
                    produced = serde_json::Value::Array(items);
                }
                Some(Frame::Object { mut iter, mut map, key }) => {
                    map.insert(key.to_owned(), produced);
                    if let Some((next_key, next)) = iter.next() {
                        stack.push(Frame::Object { iter, map, key: next_key.as_str() });
                        current = next;
                        break;
                    }
                    produced = serde_json::Value::Object(map);
                }
            }
        }
    }
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn json_inner(update: &TreeUpdate, runs: bool, secure: Option<&HashSet<u64>>) -> Value {
    let nodes = update.nodes.iter().map(|(id, n)| (id.0, n)).collect();
    let tree = Tree { nodes, focus: update.focus, runs, secure };
    let root = update.tree.as_ref().map_or_else(|| super_root(update), |t| t.root);
    tree.node(root, [0.0, 0.0], true, false).unwrap_or(Value::Null)
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn super_root(update: &TreeUpdate) -> NodeId {
    update.nodes.first().map_or(NodeId(1), |(id, _)| *id)
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl Tree<'_> {
    #[inline]
    fn is_secure(&self, id: NodeId) -> bool {
        self.secure.is_some_and(|s| s.contains(&id.0))
    }

    fn node(&self, id: NodeId, origin: [f64; 2], root: bool, ancestor_secure: bool) -> Option<Value> {
        let n = *self.nodes.get(&id.0)?;
        if (n.role() == Role::TextRun || matches!(n.class_name(), Some("\x1frune-lines" | "\x1frune-line"))) && !self.runs { return None; }
        let secure = ancestor_secure || self.is_secure(id);
        // The root's transform scales points to pixels; below it, offsets are points.
        let origin = match n.transform().filter(|_| !root) {
            Some(t) => { let c = t.as_coeffs(); [origin[0] + c[4], origin[1] + c[5]] }
            None => origin,
        };
        let mut v = json!({ "role": super::roles::name(n.role()) });
        if let Some(rd) = n.role_description() { v["roleDescription"] = rd.into(); }
        if let Some(key) = n.author_id() { v["key"] = key.into(); }
        if !secure {
            if let Some(name) = self.name(n) { v["name"] = name.into(); }
            if n.role() != Role::Label && let Some(value) = n.value() { v["value"] = value.into(); }
            if let Some(d) = n.description() { v["description"] = d.into(); }
            if let Some(p) = n.placeholder() { v["placeholder"] = p.into(); }
            if let Some(lang) = n.language().filter(|s| !s.is_empty()) { v["language"] = lang.into(); }
        }
        if n.numeric_value().is_some()
            || n.min_numeric_value().is_some()
            || n.max_numeric_value().is_some()
            || n.numeric_value_step().is_some()
        {
            v["range"] = json!([n.numeric_value(), n.min_numeric_value(), n.max_numeric_value(), n.numeric_value_step()]);
        }
        if let Some(l) = n.level() { v["level"] = (l + 1).into(); }
        if let Some(p) = n.position_in_set() { v["position"] = (p + 1).into(); }
        if let Some(s) = n.size_of_set() { v["setSize"] = s.into(); }
        if let Some(ls) = n.list_style() {
            v["listStyle"] = match ls {
                rune_a11y::ListStyle::Circle => "circle",
                rune_a11y::ListStyle::Disc => "disc",
                rune_a11y::ListStyle::Image => "image",
                rune_a11y::ListStyle::Numeric => "numeric",
                rune_a11y::ListStyle::Square => "square",
                rune_a11y::ListStyle::Other => "other",
            }.into();
        }
        if let Some(r) = n.row_count() { v["rowCount"] = r.into(); }
        if let Some(c) = n.column_count() { v["columnCount"] = c.into(); }
        if let Some(r) = n.row_index() { v["rowIndex"] = (r + 1).into(); }
        if let Some(c) = n.column_index() { v["columnIndex"] = (c + 1).into(); }
        if let Some(r) = n.row_span() { v["rowSpan"] = r.into(); }
        if let Some(c) = n.column_span() { v["columnSpan"] = c.into(); }
        if let Some(k) = n.keyboard_shortcut() { v["shortcut"] = k.into(); }
        if !secure && let Some(url) = n.url() { v["url"] = url.into(); }
        if let Some(a) = n.active_descendant().and_then(|a| self.nodes.get(&a.0)) {
            v["activeDescendant"] = a.author_id().map_or(Value::Null, Into::into);
        }
        if !n.controls().is_empty() {
            let ids: Vec<Value> = n.controls().iter()
                .filter_map(|c| self.nodes.get(&c.0))
                .map(|c| c.author_id().map_or(Value::Null, Into::into))
                .collect();
            if !ids.is_empty() { v["controls"] = Value::Array(ids); }
        }
        if !n.owns().is_empty() {
            let ids: Vec<Value> = n.owns().iter()
                .filter_map(|c| self.nodes.get(&c.0))
                .map(|c| c.author_id().map_or(Value::Null, Into::into))
                .collect();
            if !ids.is_empty() { v["owns"] = Value::Array(ids); }
        }
        if let Some(hp) = n.has_popup() {
            v["hasPopup"] = match hp {
                rune_a11y::HasPopup::Menu => "menu",
                rune_a11y::HasPopup::Listbox => "listbox",
                rune_a11y::HasPopup::Tree => "tree",
                rune_a11y::HasPopup::Grid => "grid",
                rune_a11y::HasPopup::Dialog => "dialog",
            }.into();
        }
        if let Some(o) = n.orientation() {
            v["orientation"] = match o {
                rune_a11y::Orientation::Horizontal => "horizontal",
                rune_a11y::Orientation::Vertical => "vertical",
            }.into();
        }
        if let Some(ac) = n.auto_complete() {
            v["autoComplete"] = match ac {
                rune_a11y::AutoComplete::Inline => "inline",
                rune_a11y::AutoComplete::List => "list",
                rune_a11y::AutoComplete::Both => "both",
            }.into();
        }
        if let Some(cur) = n.aria_current() {
            let s = match cur {
                rune_a11y::AriaCurrent::Page => Some("page"),
                rune_a11y::AriaCurrent::Step => Some("step"),
                rune_a11y::AriaCurrent::Location => Some("location"),
                rune_a11y::AriaCurrent::Date => Some("date"),
                rune_a11y::AriaCurrent::Time => Some("time"),
                rune_a11y::AriaCurrent::True => Some("true"),
                rune_a11y::AriaCurrent::False => None,
            };
            if let Some(s) = s {
                v["current"] = s.into();
            }
        }
        match n.sort_direction() {
            Some(rune_a11y::SortDirection::Ascending) => v["sort"] = "ascending".into(),
            Some(rune_a11y::SortDirection::Descending) => v["sort"] = "descending".into(),
            _ => {}
        }
        let mut states = Vec::new();
        if id == self.focus && !root { states.push("focused"); }
        if n.is_disabled() { states.push("disabled"); }
        if n.is_read_only() { states.push("read-only"); }
        if n.is_required() { states.push("required"); }
        if n.is_multiselectable() { states.push("multiselectable"); }
        if n.invalid().is_some() { states.push("invalid"); }
        if !secure && n.is_spelling_error() { states.push("spelling-error"); }
        if n.is_modal() { states.push("modal"); }
        if n.is_busy() { states.push("busy"); }
        match n.toggled() {
            Some(Toggled::True) => states.push("checked"),
            Some(Toggled::False) => states.push("unchecked"),
            Some(Toggled::Mixed) => states.push("mixed"),
            None => {}
        }
        match n.is_expanded() { Some(true) => states.push("expanded"), Some(false) => states.push("collapsed"), None => {} }
        match n.is_selected() { Some(true) => states.push("selected"), Some(false) => states.push("unselected"), None => {} }
        match n.live() {
            Some(rune_a11y::Live::Polite) => states.push("live-polite"),
            Some(rune_a11y::Live::Assertive) => states.push("live-assertive"),
            _ => {}
        }
        if n.clips_children() { states.push("clips"); }
        if !states.is_empty() { v["states"] = json!(states); }
        let actions: Vec<&str> = ACTIONS.iter().filter(|(a, _)| n.supports_action(*a)).map(|(_, s)| *s).collect();
        if !actions.is_empty() { v["actions"] = json!(actions); }
        if !n.custom_actions().is_empty() {
            v["customActions"] = Value::Array(
                n.custom_actions()
                    .iter()
                    .map(|a| json!({ "description": &a.description, "id": &a.id }))
                    .collect(),
            );
        }
        if let Some(b) = n.bounds() {
            v["bounds"] = json!([r1(b.x0 + origin[0]), r1(b.y0 + origin[1]), r1(b.width()), r1(b.height())]);
        }
        if let Some(y) = n.scroll_y() { v["scroll"] = json!([r1(n.scroll_x().unwrap_or(0.0)), r1(y), r1(n.scroll_y_max().unwrap_or(0.0))]); }
        if !secure && let Some(sel) = n.text_selection() {
            v["selection"] = json!([sel.anchor.node.0 & 0xffff, sel.anchor.character_index, sel.focus.node.0 & 0xffff, sel.focus.character_index]);
        }
        if !secure && n.role() == Role::TextRun {
            v["chars"] = n.character_lengths().len().into();
        }
        if !secure && !self.runs && n.role() != Role::TextRun {
            let mut errs = Vec::new();
            self.spelling_errors(n, &mut errs);
            if !errs.is_empty() {
                v["spellingErrors"] = json!(errs);
            }
        }
        let children: Vec<Value> = n.children().iter().filter_map(|c| self.node(*c, origin, false, secure)).collect();
        if !children.is_empty() { v["children"] = Value::Array(children); }
        if let Value::Object(entries) = &mut v {
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
        }
        Some(v)
    }

    /// Misspelled `TextRun` slices directly under `n` (or its inline `Heading` blocks),
    /// plus misspelled windowed/elided long-field line segments under `\x1frune-lines`.
    fn spelling_errors<'a>(&'a self, n: &'a Node, out: &mut Vec<&'a str>) {
        for c in n.children() {
            if self.is_secure(*c) { continue; }
            let Some(&c) = self.nodes.get(&c.0) else { continue };
            if c.role() == Role::TextRun {
                if c.is_spelling_error() && let Some(v) = c.value() {
                    out.push(v);
                }
            } else if c.role() == Role::Heading {
                self.spelling_errors(c, out);
            } else if c.class_name() == Some("\x1frune-lines")
                && let Some(val) = n.value()
            {
                for lc in c.children() {
                    if self.is_secure(*lc) { continue; }
                    let Some(&line) = self.nodes.get(&lc.0) else { continue };
                    if line.class_name() == Some("\x1frune-line")
                        && line.is_spelling_error()
                        && let Some((a, b)) = line.author_id().and_then(|id| id.split_once(':'))
                        && let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>())
                        && let Some(slice) = val.get(a..b)
                        && !slice.is_empty()
                    {
                        out.push(slice);
                    }
                }
            }
        }
    }

    /// The name a reader hears.
    fn name(&self, n: &Node) -> Option<String> {
        computed_name(&self.nodes, n, self.secure)
    }
}

/// The accessible name a reader hears for `n`: explicit `label`, a `Label`'s `value`, or the
/// visible descendant text/image labels for roles named by the AccessKit bridge.
#[doc(hidden)] pub fn computed_name(
    nodes: &HashMap<u64, &Node>,
    n: &Node,
    secure: Option<&HashSet<u64>>,
) -> Option<String> {
    if let Some(l) = n.label() { return Some(l.to_owned()); }
    if n.role() == Role::Label { return n.value().map(str::to_owned); }
    if !super::roles::named_by_bridge(n.role()) { return None; }
    visible_descendant_text(nodes, n, secure)
}

/// Concatenated visible descendant `Label` values and `Image` labels under `n`, traversing
/// `GenericContainer` wrappers and skipping any node in `secure`.
#[doc(hidden)] pub fn visible_descendant_text(
    nodes: &HashMap<u64, &Node>,
    n: &Node,
    secure: Option<&HashSet<u64>>,
) -> Option<String> {
    let mut out = String::new();
    let mut count = 0usize;
    collect_descendant_labels(nodes, n, secure, &mut out, &mut count);
    (count > 0).then_some(out)
}

fn collect_descendant_labels(
    nodes: &HashMap<u64, &Node>,
    n: &Node,
    secure: Option<&HashSet<u64>>,
    out: &mut String,
    count: &mut usize,
) {
    for c in n.children() {
        if secure.is_some_and(|s| s.contains(&c.0)) { continue; }
        let Some(c) = nodes.get(&c.0) else { continue };
        match c.role() {
            Role::Label => if let Some(v) = c.value() {
                if *count > 0 { out.push(' '); }
                out.push_str(v);
                *count += 1;
            },
            Role::Image => if let Some(l) = c.label() {
                if *count > 0 { out.push(' '); }
                out.push_str(l);
                *count += 1;
            },
            Role::GenericContainer => collect_descendant_labels(nodes, c, secure, out, count),
            _ => {}
        }
    }
}
