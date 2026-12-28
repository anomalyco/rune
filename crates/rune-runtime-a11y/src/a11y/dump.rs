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
fn r1(v: f64) -> Value {
    let r = (v * 10.0).round() / 10.0;
    if r.is_finite() { Value::Float(r) } else { Value::Null }
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[inline]
fn finite_opt(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite())
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
struct Tree<'a> {
    nodes: HashMap<u64, &'a Node>,
    focus: NodeId,
    /// Leave out each text field's runs (their characters' geometry): goldens read the field.
    runs: bool,
    /// AccessKit node IDs whose sensitive fields must be stripped for untrusted inspect/trace
    /// output (live OS screen-reader trees stay untouched).
    secure: Option<&'a HashSet<u64>>,
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
struct NodeFrame<'a> {
    id: u64,
    node: &'a Node,
    origin: [f64; 2],
    root: bool,
    secure: bool,
    child_idx: usize,
    children: Vec<Value>,
}

/// `update` (a whole tree) as nested JSON from its root.
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn json(update: &TreeUpdate, runs: bool) -> Value {
    json_inner(update, runs, None)
}

/// `update` as nested JSON for inspect/trace output, stripping sensitive fields (`name`, `value`,
/// `description`, `placeholder`, `language`, `roleDescription`, `range`, `shortcut`, `url`,
/// `customActions`, `selection`, `chars`, `spellingErrors`, and the `spelling-error` state) on
/// every node in `secure` and its descendants while leaving live OS screen-reader trees untouched.
///
/// Structural identifiers (`key`, `activeDescendant`, `controls`, `owns`) remain visible so
/// inspect/trace tooling can locate and correlate redacted nodes (matching `trace::tree_json_core`).
#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn json_redacted(update: &TreeUpdate, runs: bool, secure: &HashSet<u64>) -> Value {
    json_inner(update, runs, Some(secure))
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn json_inner(update: &TreeUpdate, runs: bool, secure: Option<&HashSet<u64>>) -> Value {
    let nodes = update.nodes.iter().map(|(id, n)| (id.0, n)).collect();
    let tree = Tree { nodes, focus: update.focus, runs, secure };
    let root = update.tree.as_ref().map_or_else(|| super_root(update), |t| t.root);
    tree.node(root).unwrap_or(Value::Null)
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
fn super_root(update: &TreeUpdate) -> NodeId {
    update.nodes.first().map_or(NodeId(1), |(id, _)| *id)
}

#[cfg(any(feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
impl<'t> Tree<'t> {
    #[inline]
    fn is_secure(&self, id: NodeId) -> bool {
        self.secure.is_some_and(|s| s.contains(&id.0))
    }

    #[inline]
    fn is_skipped(&self, n: &Node) -> bool {
        !self.runs
            && (n.role() == Role::TextRun
                || matches!(n.class_name(), Some("\x1frune-lines" | "\x1frune-line")))
    }

    fn push_frame(
        &self,
        id: NodeId,
        parent: Option<([f64; 2], bool)>,
        stack: &mut Vec<NodeFrame<'t>>,
        active: &mut HashSet<u64>,
    ) {
        let Some(&n) = self.nodes.get(&id.0) else { return };
        if self.is_skipped(n) || !active.insert(id.0) { return; }
        let (parent_origin, root, ancestor_secure) = match parent {
            Some((origin, secure)) => (origin, false, secure),
            None => ([0.0, 0.0], true, false),
        };
        let secure = ancestor_secure || self.is_secure(id);
        // The root's transform scales points to pixels; below it, offsets are points.
        let origin = match n.transform().filter(|_| !root) {
            Some(t) => { let c = t.as_coeffs(); [parent_origin[0] + c[4], parent_origin[1] + c[5]] }
            None => parent_origin,
        };
        stack.push(NodeFrame {
            id: id.0,
            node: n,
            origin,
            root,
            secure,
            child_idx: 0,
            children: Vec::new(),
        });
    }

    fn node(&self, root: NodeId) -> Option<Value> {
        let mut stack = Vec::new();
        let mut active = HashSet::default();
        let mut heading_errors: HashMap<u64, Vec<&'t str>> = HashMap::default();
        self.push_frame(root, None, &mut stack, &mut active);
        loop {
            let next_child = {
                let Some(frame) = stack.last_mut() else { return None };
                let ids = frame.node.children();
                if frame.child_idx < ids.len() {
                    let cid = ids[frame.child_idx];
                    frame.child_idx += 1;
                    Some((cid, frame.origin, frame.secure))
                } else {
                    None
                }
            };
            if let Some((child_id, origin, secure)) = next_child {
                self.push_frame(child_id, Some((origin, secure)), &mut stack, &mut active);
                continue;
            }
            let Some(frame) = stack.pop() else { return None };
            active.remove(&frame.id);
            let val = self.build_node_value(frame, &active, &mut heading_errors);
            if let Some(parent) = stack.last_mut() {
                parent.children.push(val);
            } else {
                return Some(val);
            }
        }
    }

    fn build_node_value(
        &self,
        frame: NodeFrame<'t>,
        active: &HashSet<u64>,
        heading_errors: &mut HashMap<u64, Vec<&'t str>>,
    ) -> Value {
        let id = NodeId(frame.id);
        let n = frame.node;
        let origin = frame.origin;
        let root = frame.root;
        let secure = frame.secure;
        let mut entries: Vec<(String, Value)> = Vec::with_capacity(8);
        entries.push(("role".into(), super::roles::name(n.role()).into()));
        if !secure && let Some(rd) = n.role_description() { entries.push(("roleDescription".into(), rd.into())); }
        if let Some(key) = n.author_id() { entries.push(("key".into(), key.into())); }
        if !secure {
            if let Some(name) = self.name(n) { entries.push(("name".into(), name.into())); }
            if n.role() != Role::Label && let Some(value) = n.value() { entries.push(("value".into(), value.into())); }
            if let Some(d) = n.description() { entries.push(("description".into(), d.into())); }
            if let Some(p) = n.placeholder() { entries.push(("placeholder".into(), p.into())); }
            if let Some(lang) = n.language().filter(|s| !s.is_empty()) { entries.push(("language".into(), lang.into())); }
            let range = [
                finite_opt(n.numeric_value()),
                finite_opt(n.min_numeric_value()),
                finite_opt(n.max_numeric_value()),
                finite_opt(n.numeric_value_step()),
            ];
            if range.iter().any(Option::is_some) {
                entries.push(("range".into(), Value::from(range)));
            }
        }
        if let Some(l) = n.level() { entries.push(("level".into(), (l + 1).into())); }
        if let Some(p) = n.position_in_set() { entries.push(("position".into(), (p + 1).into())); }
        if let Some(s) = n.size_of_set() { entries.push(("setSize".into(), s.into())); }
        if let Some(ls) = n.list_style() {
            entries.push((
                "listStyle".into(),
                match ls {
                    rune_a11y::ListStyle::Circle => "circle",
                    rune_a11y::ListStyle::Disc => "disc",
                    rune_a11y::ListStyle::Image => "image",
                    rune_a11y::ListStyle::Numeric => "numeric",
                    rune_a11y::ListStyle::Square => "square",
                    rune_a11y::ListStyle::Other => "other",
                }.into(),
            ));
        }
        if let Some(r) = n.row_count() { entries.push(("rowCount".into(), r.into())); }
        if let Some(c) = n.column_count() { entries.push(("columnCount".into(), c.into())); }
        if let Some(r) = n.row_index() { entries.push(("rowIndex".into(), (r + 1).into())); }
        if let Some(c) = n.column_index() { entries.push(("columnIndex".into(), (c + 1).into())); }
        if let Some(r) = n.row_span() { entries.push(("rowSpan".into(), r.into())); }
        if let Some(c) = n.column_span() { entries.push(("columnSpan".into(), c.into())); }
        if !secure && let Some(k) = n.keyboard_shortcut() { entries.push(("shortcut".into(), k.into())); }
        if !secure && let Some(url) = n.url() { entries.push(("url".into(), url.into())); }
        if let Some(a) = n.active_descendant().and_then(|a| self.nodes.get(&a.0)) {
            entries.push(("activeDescendant".into(), a.author_id().map_or(Value::Null, Into::into)));
        }
        if !n.controls().is_empty() {
            let ids: Vec<Value> = n.controls().iter()
                .filter_map(|c| self.nodes.get(&c.0))
                .map(|c| c.author_id().map_or(Value::Null, Into::into))
                .collect();
            if !ids.is_empty() { entries.push(("controls".into(), Value::Array(ids))); }
        }
        if !n.owns().is_empty() {
            let ids: Vec<Value> = n.owns().iter()
                .filter_map(|c| self.nodes.get(&c.0))
                .map(|c| c.author_id().map_or(Value::Null, Into::into))
                .collect();
            if !ids.is_empty() { entries.push(("owns".into(), Value::Array(ids))); }
        }
        if let Some(hp) = n.has_popup() {
            entries.push((
                "hasPopup".into(),
                match hp {
                    rune_a11y::HasPopup::Menu => "menu",
                    rune_a11y::HasPopup::Listbox => "listbox",
                    rune_a11y::HasPopup::Tree => "tree",
                    rune_a11y::HasPopup::Grid => "grid",
                    rune_a11y::HasPopup::Dialog => "dialog",
                }.into(),
            ));
        }
        if let Some(o) = n.orientation() {
            entries.push((
                "orientation".into(),
                match o {
                    rune_a11y::Orientation::Horizontal => "horizontal",
                    rune_a11y::Orientation::Vertical => "vertical",
                }.into(),
            ));
        }
        if let Some(ac) = n.auto_complete() {
            entries.push((
                "autoComplete".into(),
                match ac {
                    rune_a11y::AutoComplete::Inline => "inline",
                    rune_a11y::AutoComplete::List => "list",
                    rune_a11y::AutoComplete::Both => "both",
                }.into(),
            ));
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
                entries.push(("current".into(), s.into()));
            }
        }
        match n.sort_direction() {
            Some(rune_a11y::SortDirection::Ascending) => entries.push(("sort".into(), "ascending".into())),
            Some(rune_a11y::SortDirection::Descending) => entries.push(("sort".into(), "descending".into())),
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
        if !secure && n.is_highlighted() { states.push("highlighted"); }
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
        if !states.is_empty() { entries.push(("states".into(), Value::from(states))); }
        let actions: Vec<&str> = ACTIONS.iter().filter(|(a, _)| n.supports_action(*a)).map(|(_, s)| *s).collect();
        if !actions.is_empty() { entries.push(("actions".into(), Value::from(actions))); }
        if !secure && !n.custom_actions().is_empty() {
            entries.push((
                "customActions".into(),
                Value::Array(
                    n.custom_actions()
                        .iter()
                        .map(|a| json!({ "description": &a.description, "id": &a.id }))
                        .collect(),
                ),
            ));
        }
        if let Some(b) = n.bounds() {
            entries.push((
                "bounds".into(),
                Value::Array(vec![r1(b.x0 + origin[0]), r1(b.y0 + origin[1]), r1(b.width()), r1(b.height())]),
            ));
        }
        if let Some(y) = n.scroll_y() {
            entries.push((
                "scroll".into(),
                Value::Array(vec![r1(n.scroll_x().unwrap_or(0.0)), r1(y), r1(n.scroll_y_max().unwrap_or(0.0))]),
            ));
        }
        if !secure && let Some(sel) = n.text_selection() {
            entries.push((
                "selection".into(),
                json!([sel.anchor.node.0 & 0xffff, sel.anchor.character_index, sel.focus.node.0 & 0xffff, sel.focus.character_index]),
            ));
        }
        if !secure && n.role() == Role::TextRun {
            entries.push(("chars".into(), n.character_lengths().len().into()));
        }
        if !secure && !self.runs && n.role() != Role::TextRun {
            let mut errs = Vec::new();
            self.spelling_errors(id, n, active, heading_errors, &mut errs);
            if !errs.is_empty() {
                entries.push(("spellingErrors".into(), Value::from(errs.as_slice())));
            }
            if n.role() == Role::Heading {
                heading_errors.insert(id.0, errs);
            }
        }
        if !frame.children.is_empty() { entries.push(("children".into(), Value::Array(frame.children))); }
        rune_core::sort::small_sort_unstable_by(&mut entries, |(a, _), (b, _)| a < b);
        Value::Object(entries)
    }

    /// Misspelled `TextRun` slices directly under `root` (or its inline `Heading` blocks),
    /// plus misspelled windowed/elided long-field line segments under `\x1frune-lines`.
    fn spelling_errors(
        &self,
        root_id: NodeId,
        root: &'t Node,
        active: &HashSet<u64>,
        cached: &HashMap<u64, Vec<&'t str>>,
        out: &mut Vec<&'t str>,
    ) {
        if root.children().is_empty() { return; }
        let mut stack: Vec<(&'t Node, u64)> = root.children().iter().rev().map(|c| (root, c.0)).collect();
        let mut visited: HashSet<u64> = HashSet::default();
        while let Some((parent, cid)) = stack.pop() {
            if cid == root_id.0 || active.contains(&cid) || self.is_secure(NodeId(cid)) { continue; }
            let Some(&c) = self.nodes.get(&cid) else { continue };
            if c.role() == Role::TextRun {
                if c.is_spelling_error() && let Some(v) = c.value() {
                    out.push(v);
                }
            } else if c.role() == Role::Heading {
                if let Some(prev) = cached.get(&cid) {
                    out.extend_from_slice(prev);
                } else if visited.insert(cid) {
                    stack.extend(c.children().iter().rev().map(|gc| (c, gc.0)));
                }
            } else if c.class_name() == Some("\x1frune-lines")
                && let Some(val) = parent.value()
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
    let mut stack: Vec<u64> = n.children().iter().rev().map(|c| c.0).collect();
    let mut visited: HashSet<u64> = HashSet::default();
    while let Some(cid) = stack.pop() {
        if secure.is_some_and(|s| s.contains(&cid)) { continue; }
        let Some(&c) = nodes.get(&cid) else { continue };
        match c.role() {
            Role::Label => if let Some(v) = c.value().filter(|s| !s.is_empty()) {
                if *count > 0 { out.push(' '); }
                out.push_str(v);
                *count += 1;
            },
            Role::Image => if let Some(l) = c.label().filter(|s| !s.is_empty()) {
                if *count > 0 { out.push(' '); }
                out.push_str(l);
                *count += 1;
            },
            Role::GenericContainer => {
                if !core::ptr::eq(c, n) && visited.insert(cid) {
                    stack.extend(c.children().iter().rev().map(|gc| gc.0));
                }
            }
            _ => {}
        }
    }
}
