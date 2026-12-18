//! AT-SPI2 `org.a11y.atspi.Collection` match-rule decoding, predicate matching, iterative
//! subtree traversal, and active-descendant resolution.
//!
//! Wire types and enum discriminants match `at-spi2-core`'s `xml/Collection.xml` and
//! `atspi/atspi-constants.h`.

use std::collections::{BTreeMap, HashSet};

use rune_dbus::{DbusDecode, Decoder};

use crate::filter::{FilterResult, common_filter as filter};
use crate::model::NodeId;
use crate::roles::Role;
use crate::tree::{A11yTree, NodeRef};

use super::wire::{Interface, InterfaceSet};
use super::wrapper::NodeWrapper;

/// `ATSPI_COLLECTION_VERSION` from `at-spi2-core`'s `atspi-constants.h`.
pub(crate) const COLLECTION_VERSION: u32 = 1;

/// D-Bus signature of `AtspiMatchRule` (`(aiia{ss}iaiiasib)`).
pub(crate) const MATCH_RULE_SIGNATURE: &str = "(aiia{ss}iaiiasib)";

const MAX_ACTIVE_DESCENDANT_HOPS: u8 = 32;
const ATSPI_PREFIX: &str = "org.a11y.atspi.";

/// Returns `true` for container, root, and document roles that advertise
/// `org.a11y.atspi.Collection` (leaving leaf controls unchanged).
pub(crate) fn is_collection_role(role: Role) -> bool {
    matches!(
        role,
        Role::Document
            | Role::RootWebArea
            | Role::Window
            | Role::Main
            | Role::Region
            | Role::Dialog
            | Role::AlertDialog
            | Role::ScrollView
            | Role::Table
            | Role::List
            | Role::Tree
    )
}

/// AT-SPI2 `AtspiCollectionMatchType` discriminants (`atspi-constants.h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub(crate) enum MatchType {
    Invalid = 0,
    All = 1,
    Any = 2,
    None = 3,
    Empty = 4,
}

impl DbusDecode for MatchType {
    fn expected_signature(out: &mut String) {
        out.push('i');
    }
    fn alignment() -> usize {
        4
    }
    fn decode(dec: &mut Decoder<'_>) -> rune_dbus::Result<Self> {
        match dec.read_i32()? {
            0 => Ok(Self::Invalid),
            1 => Ok(Self::All),
            2 => Ok(Self::Any),
            3 => Ok(Self::None),
            4 => Ok(Self::Empty),
            v => Err(rune_dbus::Error::Protocol(format!(
                "invalid AT-SPI2 MatchType: {v}"
            ))),
        }
    }
}

/// AT-SPI2 `AtspiCollectionSortOrder` discriminants (`atspi-constants.h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum SortOrder {
    Invalid = 0,
    Canonical = 1,
    Flow = 2,
    Tab = 3,
    ReverseCanonical = 4,
    ReverseFlow = 5,
    ReverseTab = 6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Forward,
    Reverse,
}

impl SortOrder {
    fn direction(self) -> Option<Direction> {
        match self {
            // `Flow` / `ReverseFlow` are reserved in AT-SPI2 and follow canonical document order.
            Self::Canonical | Self::Flow => Some(Direction::Forward),
            Self::ReverseCanonical | Self::ReverseFlow => Some(Direction::Reverse),
            Self::Invalid | Self::Tab | Self::ReverseTab => None,
        }
    }
}

impl DbusDecode for SortOrder {
    fn expected_signature(out: &mut String) {
        out.push('u');
    }
    fn alignment() -> usize {
        4
    }
    fn decode(dec: &mut Decoder<'_>) -> rune_dbus::Result<Self> {
        match dec.read_u32()? {
            0 => Ok(Self::Invalid),
            1 => Ok(Self::Canonical),
            2 => Ok(Self::Flow),
            3 => Ok(Self::Tab),
            4 => Ok(Self::ReverseCanonical),
            5 => Ok(Self::ReverseFlow),
            6 => Ok(Self::ReverseTab),
            v => Err(rune_dbus::Error::Protocol(format!(
                "invalid AT-SPI2 SortOrder: {v}"
            ))),
        }
    }
}

/// AT-SPI2 `AtspiCollectionTreeTraversalType` discriminants (`atspi-constants.h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum TreeTraversalType {
    RestrictChildren = 0,
    RestrictSibling = 1,
    InOrder = 2,
}

impl DbusDecode for TreeTraversalType {
    fn expected_signature(out: &mut String) {
        out.push('u');
    }
    fn alignment() -> usize {
        4
    }
    fn decode(dec: &mut Decoder<'_>) -> rune_dbus::Result<Self> {
        match dec.read_u32()? {
            0 => Ok(Self::RestrictChildren),
            1 => Ok(Self::RestrictSibling),
            2 => Ok(Self::InOrder),
            v => Err(rune_dbus::Error::Protocol(format!(
                "invalid AT-SPI2 TreeTraversalType: {v}"
            ))),
        }
    }
}

/// Decoded `AtspiMatchRule` (`(aiia{ss}iaiiasib)`).
///
/// `states` and `roles` are arrays of 32-bit bitmask words where bit `n % 32` of word `n / 32`
/// selects AT-SPI2 enum value `n`. `attributes` stores expanded `(key, value)` pairs after
/// splitting each `a{ss}` value on unescaped `:` (matching `atk-adaptor`'s `read_mr` and Orca's
/// `AXCollection.create_match_rule`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MatchRule {
    pub(crate) states: Vec<i32>,
    pub(crate) state_match_type: MatchType,
    pub(crate) attributes: Vec<(String, String)>,
    pub(crate) attribute_match_type: MatchType,
    pub(crate) roles: Vec<i32>,
    pub(crate) role_match_type: MatchType,
    pub(crate) interfaces: Vec<String>,
    pub(crate) interface_match_type: MatchType,
    pub(crate) invert: bool,
}

impl MatchRule {
    fn is_invalid(&self) -> bool {
        self.state_match_type == MatchType::Invalid
            || self.attribute_match_type == MatchType::Invalid
            || self.role_match_type == MatchType::Invalid
            || self.interface_match_type == MatchType::Invalid
    }

    fn matches(&self, node: &NodeRef<'_>, is_window_focused: bool) -> bool {
        if self.is_invalid() {
            return false;
        }
        let w = NodeWrapper(node);
        let ok = match_roles(&self.roles, self.role_match_type, w.role() as u32)
            && match_states(
                &self.states,
                self.state_match_type,
                w.state(is_window_focused).bits(),
            )
            && match_interfaces(&w, &self.interfaces, self.interface_match_type)
            && match_attributes(&w, &self.attributes, self.attribute_match_type);
        if self.invert { !ok } else { ok }
    }
}

impl DbusDecode for MatchRule {
    fn expected_signature(out: &mut String) {
        out.push_str(MATCH_RULE_SIGNATURE);
    }
    fn alignment() -> usize {
        8
    }
    fn decode(dec: &mut Decoder<'_>) -> rune_dbus::Result<Self> {
        dec.read_struct(|dec| {
            let states = Vec::<i32>::decode(dec)?;
            let state_match_type = MatchType::decode(dec)?;
            let raw_attrs = BTreeMap::<String, String>::decode(dec)?;
            let attribute_match_type = MatchType::decode(dec)?;
            let roles = Vec::<i32>::decode(dec)?;
            let role_match_type = MatchType::decode(dec)?;
            let interfaces = Vec::<String>::decode(dec)?;
            let interface_match_type = MatchType::decode(dec)?;
            let invert = dec.read_bool()?;
            let mut attributes = Vec::with_capacity(raw_attrs.len());
            for (key, raw_value) in raw_attrs {
                for value in split_attribute_values(&raw_value) {
                    attributes.push((key.clone(), value));
                }
            }
            Ok(Self {
                states,
                state_match_type,
                attributes,
                attribute_match_type,
                roles,
                role_match_type,
                interfaces,
                interface_match_type,
                invert,
            })
        })
    }
}

/// Splits a D-Bus `MatchRule` attribute value on unescaped `:` and unescapes backslash sequences,
/// matching how Orca packs multiple candidate values per key into `a{ss}`.
fn split_attribute_values(raw: &str) -> Vec<String> {
    if !raw.contains([':', '\\']) {
        return vec![raw.to_owned()];
    }
    let mut values = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == ':' {
            values.push(core::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    if escaped {
        current.push('\\');
    }
    values.push(current);
    values
}

fn match_empty(kind: MatchType, actual_is_empty: impl FnOnce() -> bool) -> bool {
    match kind {
        MatchType::Invalid => false,
        MatchType::All | MatchType::Any | MatchType::None => true,
        MatchType::Empty => actual_is_empty(),
    }
}

fn match_states(rule_words: &[i32], kind: MatchType, actual_bits: u64) -> bool {
    if rule_words.iter().all(|&w| w == 0) {
        return match_empty(kind, || actual_bits == 0);
    }
    let word = |i: usize| match i {
        0 => actual_bits as u32,
        1 => (actual_bits >> 32) as u32,
        _ => 0,
    };
    let mut it = rule_words.iter().enumerate();
    match kind {
        MatchType::Invalid => false,
        MatchType::All | MatchType::Empty => it.all(|(i, &w)| ((w as u32) & !word(i)) == 0),
        MatchType::Any => it.any(|(i, &w)| ((w as u32) & word(i)) != 0),
        MatchType::None => it.all(|(i, &w)| ((w as u32) & word(i)) == 0),
    }
}

fn match_roles(rule_words: &[i32], kind: MatchType, role: u32) -> bool {
    let set_bits = rule_words
        .iter()
        .fold(0u32, |acc, &w| acc.saturating_add((w as u32).count_ones()));
    if set_bits == 0 {
        // Every accessible node carries one role, so its role set is never empty.
        return match_empty(kind, || false);
    }
    let has_role = rule_words
        .get((role / 32) as usize)
        .is_some_and(|&w| ((w as u32) & (1u32 << (role % 32))) != 0);
    match kind {
        MatchType::Invalid => false,
        MatchType::All | MatchType::Empty => set_bits == 1 && has_role,
        MatchType::Any => has_role,
        MatchType::None => !has_role,
    }
}

fn match_attributes(
    wrapper: &NodeWrapper<'_>,
    required: &[(String, String)],
    kind: MatchType,
) -> bool {
    if required.is_empty() {
        return match_empty(kind, || wrapper.attributes().is_empty());
    }
    let attrs = wrapper.attributes();
    let has = |(key, val): &(String, String)| {
        attrs
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case(key) && v.eq_ignore_ascii_case(val))
    };
    match kind {
        MatchType::Invalid => false,
        MatchType::All | MatchType::Empty => required.iter().all(has),
        MatchType::Any => required.iter().any(has),
        MatchType::None => required.iter().all(|pair| !has(pair)),
    }
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

fn node_matches_interface(wrapper: &NodeWrapper<'_>, ifaces: InterfaceSet, spec: &str) -> bool {
    let name = strip_prefix_ascii_ci(spec, ATSPI_PREFIX).unwrap_or(spec);
    if let Some(rest) = strip_prefix_ascii_ci(name, "action(") {
        let Some(action) = rest.strip_suffix(')') else {
            return false;
        };
        if action.is_empty() || !ifaces.contains(Interface::Action) {
            return false;
        }
        return (wrapper.0.is_clickable(&filter) && action.eq_ignore_ascii_case("click"))
            || wrapper
                .custom_actions()
                .iter()
                .any(|a| a.description.eq_ignore_ascii_case(action));
    }
    if name.eq_ignore_ascii_case("action") {
        return ifaces.contains(Interface::Action) && wrapper.n_actions() > 0;
    }
    Interface::ALL.into_iter().any(|iface| {
        ifaces.contains(iface)
            && iface
                .as_dbus_name()
                .strip_prefix(ATSPI_PREFIX)
                .is_some_and(|short| short.eq_ignore_ascii_case(name))
    })
}

fn match_interfaces(wrapper: &NodeWrapper<'_>, specs: &[String], kind: MatchType) -> bool {
    if specs.is_empty() {
        return match_empty(kind, || wrapper.interfaces().is_empty());
    }
    let ifaces = wrapper.interfaces();
    match kind {
        MatchType::Invalid => false,
        MatchType::All | MatchType::Empty => specs
            .iter()
            .all(|s| node_matches_interface(wrapper, ifaces, s)),
        MatchType::Any => specs
            .iter()
            .any(|s| node_matches_interface(wrapper, ifaces, s)),
        MatchType::None => specs
            .iter()
            .all(|s| !node_matches_interface(wrapper, ifaces, s)),
    }
}

struct Walk<'a> {
    rule: &'a MatchRule,
    is_window_focused: bool,
    visited: HashSet<NodeId>,
    limit: usize,
    out: Vec<NodeId>,
}

impl<'a> Walk<'a> {
    fn start(
        rule: &'a MatchRule,
        is_window_focused: bool,
        sortby: SortOrder,
        count: i32,
    ) -> Option<(Self, Direction)> {
        if count < 0 || rule.is_invalid() {
            return None;
        }
        let direction = sortby.direction()?;
        let limit = if count == 0 {
            usize::MAX
        } else {
            count as usize
        };
        let walk = Self {
            rule,
            is_window_focused,
            visited: HashSet::new(),
            limit,
            out: Vec::new(),
        };
        Some((walk, direction))
    }

    fn is_full(&self) -> bool {
        self.out.len() >= self.limit
    }

    fn try_visit(&mut self, node: &NodeRef<'_>) {
        if !self.is_full()
            && self.visited.insert(node.id())
            && self.rule.matches(node, self.is_window_focused)
        {
            self.out.push(node.id());
        }
    }

    /// Iterative canonical pre-order walk over `roots` (in slice order), stopping immediately
    /// before `stop_at` or after visiting a node in `stop_after_if_shallow` when `!traverse`.
    fn push_forward(
        &mut self,
        roots: Vec<NodeRef<'_>>,
        traverse: bool,
        stop_at: Option<NodeId>,
        stop_after_if_shallow: Option<&HashSet<NodeId>>,
    ) {
        if self.is_full() || roots.is_empty() {
            return;
        }
        let mut stack: Vec<NodeRef<'_>> = roots.into_iter().rev().collect();
        while let Some(node) = stack.pop() {
            let id = node.id();
            if stop_at == Some(id) {
                return;
            }
            if !self.visited.insert(id) {
                continue;
            }
            if self.rule.matches(&node, self.is_window_focused) {
                self.out.push(id);
                if self.is_full() {
                    return;
                }
            }
            if traverse {
                stack.extend(node.filtered_children(&filter).rev());
            } else if stop_after_if_shallow.is_some_and(|set| set.contains(&id)) {
                return;
            }
        }
    }

    /// Iterative exact reverse of canonical pre-order (right-to-left post-order) over `roots`.
    fn push_reverse(&mut self, roots: Vec<NodeRef<'_>>, traverse: bool) {
        if self.is_full() || roots.is_empty() {
            return;
        }
        let mut stack: Vec<(NodeRef<'_>, bool)> = roots.into_iter().map(|n| (n, false)).collect();
        while let Some((node, expanded)) = stack.pop() {
            let id = node.id();
            if !expanded {
                if !self.visited.insert(id) {
                    continue;
                }
                if traverse {
                    stack.push((node, true));
                    stack.extend(node.filtered_children(&filter).map(|c| (c, false)));
                    continue;
                }
            }
            if self.rule.matches(&node, self.is_window_focused) {
                self.out.push(id);
                if self.is_full() {
                    return;
                }
            }
        }
    }

    fn push_directed(&mut self, roots: Vec<NodeRef<'_>>, direction: Direction, traverse: bool) {
        match direction {
            Direction::Forward => self.push_forward(roots, traverse, None, None),
            Direction::Reverse => self.push_reverse(roots, traverse),
        }
    }
}

/// Returns `[(current, parent), ..., (top_child, collection)]` when `current` lies inside
/// `collection`'s filtered subtree (empty when `current == collection`), or `None` if `current`
/// is filtered out or outside `collection`.
fn ancestor_chain<'a>(
    collection: NodeRef<'a>,
    current: NodeRef<'a>,
) -> Option<Vec<(NodeRef<'a>, NodeRef<'a>)>> {
    if current.id() == collection.id() {
        return Some(Vec::new());
    }
    if filter(&current) != FilterResult::Include {
        return None;
    }
    let mut chain = Vec::new();
    let mut seen = HashSet::from([current.id()]);
    let mut cur = current;
    while let Some(parent) = cur.filtered_parent(&filter) {
        chain.push((cur, parent));
        if parent.id() == collection.id() {
            return Some(chain);
        }
        if !seen.insert(parent.id()) {
            return None;
        }
        cur = parent;
    }
    None
}

fn children_of(node: NodeRef<'_>) -> Vec<NodeRef<'_>> {
    node.filtered_children(&filter).collect()
}

fn following_siblings<'a>(child: NodeRef<'a>, parent: NodeRef<'a>) -> Vec<NodeRef<'a>> {
    let target = child.id();
    parent
        .filtered_children(&filter)
        .skip_while(|c| c.id() != target)
        .skip(1)
        .collect()
}

fn preceding_siblings<'a>(child: NodeRef<'a>, parent: NodeRef<'a>) -> Vec<NodeRef<'a>> {
    let target = child.id();
    parent
        .filtered_children(&filter)
        .take_while(|c| c.id() != target)
        .collect()
}

/// Returns matching descendants of `collection` (excluding `collection` itself).
/// When `traverse` is `false`, inspects only direct filtered children (matching `Collection.xml`).
pub(crate) fn get_matches(
    collection: NodeRef<'_>,
    is_window_focused: bool,
    rule: &MatchRule,
    sortby: SortOrder,
    count: i32,
    traverse: bool,
) -> Vec<NodeId> {
    let Some((mut walk, direction)) = Walk::start(rule, is_window_focused, sortby, count) else {
        return Vec::new();
    };
    walk.push_directed(children_of(collection), direction, traverse);
    walk.out
}

/// Returns matching descendants strictly after `current` within `collection`, honoring `tree_limit`,
/// `sortby`, `count`, and `traverse`.
pub(crate) fn get_matches_from(
    collection: NodeRef<'_>,
    current: NodeRef<'_>,
    is_window_focused: bool,
    rule: &MatchRule,
    sortby: SortOrder,
    tree_limit: TreeTraversalType,
    count: i32,
    traverse: bool,
) -> Vec<NodeId> {
    let Some((mut walk, direction)) = Walk::start(rule, is_window_focused, sortby, count) else {
        return Vec::new();
    };
    let Some(chain) = ancestor_chain(collection, current) else {
        return Vec::new();
    };
    match tree_limit {
        TreeTraversalType::RestrictChildren => {
            walk.push_directed(children_of(current), direction, traverse);
        }
        TreeTraversalType::RestrictSibling | TreeTraversalType::InOrder => {
            if chain.is_empty() {
                if tree_limit == TreeTraversalType::InOrder {
                    walk.push_directed(children_of(collection), direction, traverse);
                }
                return walk.out;
            }
            let levels = if tree_limit == TreeTraversalType::RestrictSibling {
                &chain[..1]
            } else {
                &chain[..]
            };
            match direction {
                Direction::Forward => {
                    if traverse {
                        walk.push_forward(children_of(current), true, None, None);
                    }
                    for &(child, parent) in levels {
                        walk.push_forward(following_siblings(child, parent), traverse, None, None);
                    }
                }
                Direction::Reverse => {
                    for &(child, parent) in levels.iter().rev() {
                        walk.push_reverse(following_siblings(child, parent), traverse);
                    }
                    if traverse {
                        walk.push_reverse(children_of(current), true);
                    }
                }
            }
        }
    }
    walk.out
}

/// Returns matching descendants strictly before `current` within `collection` (or within
/// `current`'s filtered parent when `limit_scope` is `true`).
///
/// Matches GNOME `at-spi2-core`'s `atk-adaptor/adaptors/collection-adaptor.c`:
/// - `TreeTraversalType::InOrder` (`GetMatchesInBackOrder`) walks backward from `current` toward
///   the scope root, stopping after `count` matches when `count > 0`, and reverses only for
///   `ReverseCanonical` / `ReverseFlow` (so `Canonical` / `Flow` returns matches nearest-first).
/// - `RestrictChildren` and `RestrictSibling` (`GetMatchesTo`) walk forward from the scope root
///   up to `current`, stopping after `count` matches when `count > 0`, and reverse for
///   `Canonical` / `Flow` (matching `return_and_free_array(..., sortby != REVERSE_CANONICAL)`).
/// - Honors `limit_scope` and `traverse` across all three traversal modes so `InOrder` queries
///   never escape the requested parent scope or descend when `traverse == false`.
pub(crate) fn get_matches_to(
    collection: NodeRef<'_>,
    current: NodeRef<'_>,
    is_window_focused: bool,
    rule: &MatchRule,
    sortby: SortOrder,
    tree_limit: TreeTraversalType,
    limit_scope: bool,
    count: i32,
    traverse: bool,
) -> Vec<NodeId> {
    let Some((mut walk, direction)) = Walk::start(rule, is_window_focused, sortby, count) else {
        return Vec::new();
    };
    let Some(chain) = ancestor_chain(collection, current) else {
        return Vec::new();
    };
    let Some(&(_, parent)) = chain.first() else {
        return Vec::new();
    };
    let (scope, scoped) = if limit_scope {
        (parent, &chain[..1])
    } else {
        (collection, &chain[..])
    };
    let ancestors = || {
        scoped
            .iter()
            .skip(1)
            .map(|(c, _)| c.id())
            .collect::<HashSet<_>>()
    };
    match tree_limit {
        TreeTraversalType::InOrder => {
            if !traverse {
                let anc = ancestors();
                let mut direct = Vec::new();
                for child in scope.filtered_children(&filter) {
                    if child.id() == current.id() {
                        break;
                    }
                    direct.push(child);
                    if anc.contains(&child.id()) {
                        break;
                    }
                }
                walk.push_reverse(direct, false);
            } else {
                for &(child, par) in scoped {
                    if walk.is_full() {
                        break;
                    }
                    walk.push_reverse(preceding_siblings(child, par), true);
                    if par.id() != scope.id() {
                        walk.try_visit(&par);
                    }
                }
            }
            if direction == Direction::Reverse {
                walk.out.reverse();
            }
        }
        TreeTraversalType::RestrictChildren | TreeTraversalType::RestrictSibling => {
            let anc = ancestors();
            walk.push_forward(children_of(scope), traverse, Some(current.id()), Some(&anc));
            if direction == Direction::Forward {
                walk.out.reverse();
            }
        }
    }
    walk.out
}

/// Follows `active_descendant` links from `collection` (cycle-safe, bounded) and returns the
/// resolved visible descendant if it lies strictly inside `collection`'s filtered subtree.
pub(crate) fn active_descendant(collection: NodeRef<'_>, tree: &A11yTree) -> Option<NodeId> {
    let mut cur = collection;
    let mut seen = HashSet::from([cur.id()]);
    for _ in 0..MAX_ACTIVE_DESCENDANT_HOPS {
        let Some(next_id) = cur.data().active_descendant() else {
            break;
        };
        if !seen.insert(next_id) {
            break;
        }
        let Some(next) = tree.node_by_id(next_id) else {
            break;
        };
        cur = next;
    }
    if cur.id() == collection.id() {
        return None;
    }
    ancestor_chain(collection, cur)
        .is_some()
        .then_some(cur.id())
}
