//! Arena-backed parse tree tracking explicit TOML v1.0 table and array kinds.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::error::TomlErrorKind;
use crate::value::Value;

/// Explicit definition state of a TOML table during parsing.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum TableKind {
    /// Document root table.
    Root,
    /// Implicit super-table created as an ancestor of a `[table]` or `[[aot]]` header.
    Super,
    /// Explicitly defined table (or a dotted table sealed when leaving its enclosing header).
    Explicit,
    /// Intermediate table created by a dotted key in the currently active scope.
    Dotted,
    /// Inline table (and any dotted descendant sealed when the enclosing `{ ... }` closes).
    Inline,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ArrayKind {
    Static,
    ArrayOfTables,
}

enum Node {
    Scalar(Value),
    Array {
        kind: ArrayKind,
        items: Vec<usize>,
    },
    Table {
        kind: TableKind,
        depth: usize,
        in_aot: bool,
        entries: Vec<(String, usize)>,
        index: Option<BTreeMap<String, usize>>,
    },
}

/// Entry count above which a table lazily builds a `BTreeMap` index for `O(log N)` lookups.
const TABLE_INDEX_THRESHOLD: usize = 32;

/// Flat node arena owned by the parser while enforcing TOML v1.0 redefinition rules.
pub(crate) struct Arena {
    nodes: Vec<Node>,
    pending_dotted: Vec<usize>,
    max_depth: usize,
}

impl Arena {
    pub(crate) fn new(max_depth: usize) -> Self {
        let root = Node::Table {
            kind: TableKind::Root,
            depth: 0,
            in_aot: false,
            entries: Vec::new(),
            index: None,
        };
        Self {
            nodes: vec![root],
            pending_dotted: Vec::new(),
            max_depth,
        }
    }

    pub(crate) fn pending_mark(&self) -> usize {
        self.pending_dotted.len()
    }

    pub(crate) fn check_child_depth(&self, parent_depth: usize) -> Result<usize, TomlErrorKind> {
        let next = parent_depth + 1;
        if next > self.max_depth {
            Err(TomlErrorKind::MaxDepthExceeded)
        } else {
            Ok(next)
        }
    }

    pub(crate) fn push_scalar(&mut self, value: Value) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(Node::Scalar(value));
        idx
    }

    pub(crate) fn push_static_array(&mut self) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(Node::Array {
            kind: ArrayKind::Static,
            items: Vec::new(),
        });
        idx
    }

    pub(crate) fn array_push(&mut self, arr_idx: usize, item: usize) {
        match &mut self.nodes[arr_idx] {
            Node::Array { items, .. } => items.push(item),
            _ => unreachable!("expected array node"),
        }
    }

    pub(crate) fn push_table(&mut self, kind: TableKind, depth: usize, in_aot: bool) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(Node::Table {
            kind,
            depth,
            in_aot,
            entries: Vec::new(),
            index: None,
        });
        idx
    }

    pub(crate) fn table_depth(&self, idx: usize) -> usize {
        match self.nodes[idx] {
            Node::Table { depth, .. } => depth,
            _ => unreachable!("expected table node"),
        }
    }

    pub(crate) fn table_in_aot(&self, idx: usize) -> bool {
        match self.nodes[idx] {
            Node::Table { in_aot, .. } => in_aot,
            _ => unreachable!("expected table node"),
        }
    }

    fn table_get(&self, idx: usize, key: &str) -> Option<usize> {
        match &self.nodes[idx] {
            Node::Table { entries, index, .. } => match index {
                Some(map) => map.get(key).copied(),
                None => entries.iter().find(|(k, _)| k == key).map(|(_, v)| *v),
            },
            _ => unreachable!("expected table node"),
        }
    }

    pub(crate) fn table_insert(&mut self, idx: usize, key: String, value: usize) {
        match &mut self.nodes[idx] {
            Node::Table { entries, index, .. } => {
                if let Some(map) = index {
                    map.insert(key.clone(), value);
                } else if entries.len() >= TABLE_INDEX_THRESHOLD {
                    let mut map = BTreeMap::new();
                    for (k, v) in entries.iter() {
                        map.insert(k.clone(), *v);
                    }
                    map.insert(key.clone(), value);
                    *index = Some(map);
                }
                entries.push((key, value));
            }
            _ => unreachable!("expected table node"),
        }
    }

    pub(crate) fn seal_pending(&mut self, base: usize, target: TableKind) {
        for node_idx in self.pending_dotted.drain(base..) {
            if let Node::Table { kind, .. } = &mut self.nodes[node_idx] {
                *kind = target;
            }
        }
    }

    /// Traverses or creates the target table for a `[table]` or `[[array_of_tables]]` header.
    /// Returns `(table_node_idx, in_aot)`.
    pub(crate) fn open_header(
        &mut self,
        keys: &[Cow<'_, str>],
        is_aot: bool,
    ) -> Result<(usize, bool), TomlErrorKind> {
        let mut cur = 0usize;
        let mut in_aot = false;
        let Some((last, parents)) = keys.split_last() else {
            return Err(TomlErrorKind::ExpectedKey);
        };
        for seg in parents {
            (cur, in_aot) = self.step_header_parent(cur, in_aot, seg.as_ref())?;
        }
        if is_aot {
            cur = self.step_header_aot(cur, last.as_ref())?;
            in_aot = true;
        } else {
            (cur, in_aot) = self.step_header_table(cur, in_aot, last.as_ref())?;
        }
        Ok((cur, in_aot))
    }

    fn step_header_parent(
        &mut self,
        cur: usize,
        in_aot: bool,
        seg: &str,
    ) -> Result<(usize, bool), TomlErrorKind> {
        let Some(node_idx) = self.table_get(cur, seg) else {
            let depth = self.check_child_depth(self.table_depth(cur))?;
            let child = self.push_table(TableKind::Super, depth, in_aot);
            self.table_insert(cur, String::from(seg), child);
            return Ok((child, in_aot));
        };
        match &self.nodes[node_idx] {
            Node::Table {
                kind,
                in_aot: child_aot,
                ..
            } => {
                if *kind == TableKind::Inline {
                    return Err(TomlErrorKind::ImmutableInlineTable);
                }
                Ok((node_idx, *child_aot))
            }
            Node::Array {
                kind: ArrayKind::ArrayOfTables,
                items,
            } => {
                let last_elem = *items.last().expect("array of tables is never empty");
                Ok((last_elem, true))
            }
            Node::Array {
                kind: ArrayKind::Static,
                ..
            }
            | Node::Scalar(_) => Err(TomlErrorKind::RedefinedTable),
        }
    }

    fn step_header_aot(&mut self, cur: usize, seg: &str) -> Result<usize, TomlErrorKind> {
        let depth = self.check_child_depth(self.table_depth(cur))?;
        match self.table_get(cur, seg) {
            None => {
                let elem = self.push_table(TableKind::Explicit, depth, true);
                let arr = self.nodes.len();
                self.nodes.push(Node::Array {
                    kind: ArrayKind::ArrayOfTables,
                    items: vec![elem],
                });
                self.table_insert(cur, String::from(seg), arr);
                Ok(elem)
            }
            Some(node_idx) => {
                let is_aot_arr = matches!(
                    self.nodes[node_idx],
                    Node::Array {
                        kind: ArrayKind::ArrayOfTables,
                        ..
                    }
                );
                if !is_aot_arr {
                    return Err(TomlErrorKind::RedefinedTable);
                }
                let elem = self.push_table(TableKind::Explicit, depth, true);
                self.array_push(node_idx, elem);
                Ok(elem)
            }
        }
    }

    fn step_header_table(
        &mut self,
        cur: usize,
        in_aot: bool,
        seg: &str,
    ) -> Result<(usize, bool), TomlErrorKind> {
        let Some(node_idx) = self.table_get(cur, seg) else {
            let depth = self.check_child_depth(self.table_depth(cur))?;
            let child = self.push_table(TableKind::Explicit, depth, in_aot);
            self.table_insert(cur, String::from(seg), child);
            return Ok((child, in_aot));
        };
        match &mut self.nodes[node_idx] {
            Node::Table {
                kind,
                in_aot: child_aot,
                ..
            } => match *kind {
                TableKind::Super => {
                    *kind = TableKind::Explicit;
                    Ok((node_idx, *child_aot))
                }
                TableKind::Inline => Err(TomlErrorKind::ImmutableInlineTable),
                TableKind::Root | TableKind::Explicit | TableKind::Dotted => {
                    Err(TomlErrorKind::DuplicateTable)
                }
            },
            Node::Array { .. } | Node::Scalar(_) => Err(TomlErrorKind::RedefinedTable),
        }
    }

    /// Resolves intermediate segments of a dotted key and verifies the leaf key is absent.
    /// Returns `(target_table_idx, target_depth)`.
    pub(crate) fn resolve_dotted_target(
        &mut self,
        start_table: usize,
        keys: &[Cow<'_, str>],
    ) -> Result<(usize, usize), TomlErrorKind> {
        let mut cur = start_table;
        let Some((leaf, parents)) = keys.split_last() else {
            return Err(TomlErrorKind::ExpectedKey);
        };
        for seg in parents {
            let parent_in_aot = self.table_in_aot(cur);
            let key: &str = seg.as_ref();
            match self.table_get(cur, key) {
                None => {
                    let depth = self.check_child_depth(self.table_depth(cur))?;
                    let child = self.push_table(TableKind::Dotted, depth, parent_in_aot);
                    self.pending_dotted.push(child);
                    self.table_insert(cur, String::from(key), child);
                    cur = child;
                }
                Some(node_idx) => match &mut self.nodes[node_idx] {
                    Node::Table { kind, .. } => match *kind {
                        TableKind::Dotted => cur = node_idx,
                        TableKind::Super => {
                            *kind = TableKind::Dotted;
                            self.pending_dotted.push(node_idx);
                            cur = node_idx;
                        }
                        TableKind::Inline => return Err(TomlErrorKind::ImmutableInlineTable),
                        TableKind::Root | TableKind::Explicit => {
                            return Err(TomlErrorKind::DuplicateKey);
                        }
                    },
                    Node::Array { .. } | Node::Scalar(_) => {
                        return Err(TomlErrorKind::DuplicateKey);
                    }
                },
            }
        }
        if self.table_get(cur, leaf.as_ref()).is_some() {
            return Err(TomlErrorKind::DuplicateKey);
        }
        Ok((cur, self.table_depth(cur)))
    }

    /// Materializes the root node into an owned [`Value`] iteratively without recursion.
    pub(crate) fn into_value(mut self) -> Value {
        enum BuildFrame {
            Array {
                iter: alloc::vec::IntoIter<usize>,
                out: Vec<Value>,
            },
            Table {
                iter: alloc::vec::IntoIter<(String, usize)>,
                out: Vec<(String, Value)>,
                key: String,
            },
        }

        let mut stack: Vec<BuildFrame> = Vec::new();
        let mut cur_idx = 0usize;
        loop {
            let node = core::mem::replace(
                &mut self.nodes[cur_idx],
                Node::Scalar(Value::Bool(false)),
            );
            let mut produced = match node {
                Node::Scalar(value) => value,
                Node::Array { items, .. } => {
                    let cap = items.len();
                    let mut iter = items.into_iter();
                    if let Some(first) = iter.next() {
                        stack.push(BuildFrame::Array {
                            iter,
                            out: Vec::with_capacity(cap),
                        });
                        cur_idx = first;
                        continue;
                    }
                    Value::Array(Vec::new())
                }
                Node::Table { entries, .. } => {
                    let cap = entries.len();
                    let mut iter = entries.into_iter();
                    if let Some((key, first)) = iter.next() {
                        stack.push(BuildFrame::Table {
                            iter,
                            out: Vec::with_capacity(cap),
                            key,
                        });
                        cur_idx = first;
                        continue;
                    }
                    Value::Table(Vec::new())
                }
            };

            loop {
                let Some(top) = stack.last_mut() else {
                    return produced;
                };
                match top {
                    BuildFrame::Array { iter, out } => {
                        out.push(produced);
                        if let Some(next) = iter.next() {
                            cur_idx = next;
                            break;
                        }
                        let Some(BuildFrame::Array { out, .. }) = stack.pop() else {
                            unreachable!()
                        };
                        produced = Value::Array(out);
                    }
                    BuildFrame::Table { iter, out, key } => {
                        let finished_key = core::mem::take(key);
                        out.push((finished_key, produced));
                        if let Some((next_key, next)) = iter.next() {
                            *key = next_key;
                            cur_idx = next;
                            break;
                        }
                        let Some(BuildFrame::Table { out, .. }) = stack.pop() else {
                            unreachable!()
                        };
                        produced = Value::Table(out);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use core::fmt::Write as _;

    use crate::{Value, parse};

    #[test]
    fn large_flat_table_preserves_order_and_rejects_duplicates() {
        let count = 2_000usize;
        let mut src = String::new();
        for i in 0..count {
            writeln!(src, "k{i} = {i}").unwrap();
        }
        let parsed = parse(&src).unwrap();
        let Value::Table(entries) = &parsed else {
            panic!("expected root table");
        };
        assert_eq!(entries.len(), count);
        assert_eq!(entries[0].0, "k0");
        assert_eq!(entries[31].0, "k31");
        assert_eq!(entries[32].0, "k32");
        assert_eq!(entries[count - 1].0, "k1999");

        // Duplicates both before and after the index threshold must still be rejected.
        for dup_key in ["k0", "k31", "k32", "k1999"] {
            let mut dup = src.clone();
            writeln!(dup, "{dup_key} = 0").unwrap();
            assert!(parse(&dup).is_err(), "duplicate {dup_key} should fail");
        }
    }

    #[test]
    fn large_table_dotted_and_subtable_lookups_stay_consistent() {
        let mut src = String::new();
        for i in 0..100usize {
            writeln!(src, "t{i}.a = {i}").unwrap();
        }
        src.push_str("t5.b = 1\nt90.b = 2\n");
        let parsed = parse(&src).unwrap();
        let Value::Table(entries) = &parsed else {
            panic!("expected root table");
        };
        assert_eq!(entries.len(), 100);
        src.push_str("[t90]\nc = 3\n");
        assert!(parse(&src).is_err());
    }
}
