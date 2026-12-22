//! Reusable [`BridgeChangeHandler`] delta collector for incremental [`super::AndroidTreeIndex`]
//! updates (zero steady-state heap allocations once warmed).

use rune_a11y::{Action, Affine, BridgeChangeHandler, ChangeFlags, Node, NodeId, NodeRef, Role};
use rune_core::fx::FxHashSet;

pub(super) const UPD_BOUNDS: u16 = 1 << 0;
pub(super) const UPD_TRANSFORM: u16 = 1 << 1;
pub(super) const UPD_SELF_ONLY: u16 = 1 << 2;
pub(super) const UPD_SPOKEN: u16 = 1 << 3;
pub(super) const UPD_LABEL_SOURCE: u16 = 1 << 5;
pub(super) const UPD_COLLECTION_ATTR: u16 = 1 << 6;
pub(super) const UPD_STRUCTURE: u16 = 1 << 7;
pub(super) const UPD_CHILDREN: u16 = 1 << 8;
pub(super) const UPD_HIDDEN_TRUE: u16 = 1 << 9;
pub(super) const UPD_HIDDEN_FALSE: u16 = 1 << 10;
pub(super) const UPD_TEXT_RUN_ROLE: u16 = 1 << 11;
pub(super) const UPD_REPARENTED: u16 = 1 << 12;

#[derive(Clone, Copy)]
pub(super) struct RemovedEntry {
    pub(super) id: NodeId,
    pub(super) old_parent: Option<(NodeId, usize)>,
    pub(super) old_role: Role,
}

#[derive(Clone, Copy)]
pub(super) struct UpdatedEntry {
    pub(super) id: NodeId,
    pub(super) old_parent: Option<(NodeId, usize)>,
    pub(super) bits: u16,
    pub(super) child_diff_start: usize,
    pub(super) child_diff_end: usize,
}

/// Captured delta for one canonical `A11yTree` transaction.
#[derive(Default)]
pub(crate) struct AndroidDelta {
    pub(super) full_rebuild: bool,
    pub(super) added: Vec<NodeId>,
    pub(super) removed: Vec<RemovedEntry>,
    pub(super) detached_children: Vec<NodeId>,
    pub(super) updated: Vec<UpdatedEntry>,
    new_child_scratch: FxHashSet<u64>,
    limit: usize,
    seen_events: usize,
}

impl AndroidDelta {
    pub(super) fn reset(&mut self, eligible: bool, cached_len: usize) {
        self.full_rebuild = !eligible || cached_len == 0;
        self.added.clear();
        self.removed.clear();
        self.detached_children.clear();
        self.updated.clear();
        self.new_child_scratch.clear();
        self.limit = (cached_len / 4).max(32);
        self.seen_events = 0;
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.updated.is_empty()
    }

    #[inline]
    fn bump(&mut self) -> bool {
        self.seen_events += 1;
        if self.seen_events > self.limit {
            self.full_rebuild = true;
            return false;
        }
        true
    }

    fn record_detached_from_diff(&mut self, old_c: &[NodeId], new_c: &[NodeId]) -> (usize, usize) {
        let mut prefix = 0usize;
        let min_len = old_c.len().min(new_c.len());
        while prefix < min_len && old_c[prefix] == new_c[prefix] {
            prefix += 1;
        }
        let mut old_end = old_c.len();
        let mut new_end = new_c.len();
        while old_end > prefix && new_end > prefix && old_c[old_end - 1] == new_c[new_end - 1] {
            old_end -= 1;
            new_end -= 1;
        }
        let mid_old = &old_c[prefix..old_end];
        let mid_new = &new_c[prefix..new_end];
        if !mid_old.is_empty() {
            if mid_new.is_empty() {
                self.detached_children.extend_from_slice(mid_old);
            } else if mid_new.len() <= 16 {
                for &cid in mid_old {
                    if !mid_new.contains(&cid) {
                        self.detached_children.push(cid);
                    }
                }
            } else {
                self.new_child_scratch.clear();
                self.new_child_scratch.extend(mid_new.iter().map(|id| id.0));
                for &cid in mid_old {
                    if !self.new_child_scratch.contains(&cid.0) {
                        self.detached_children.push(cid);
                    }
                }
            }
        }
        (prefix, new_end)
    }
}

impl BridgeChangeHandler for AndroidDelta {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        if self.full_rebuild || !self.bump() {
            return;
        }
        self.added.push(node.id());
    }

    fn node_updated(&mut self, old_ref: &NodeRef<'_>, new_ref: &NodeRef<'_>, flags: ChangeFlags) {
        if self.full_rebuild {
            return;
        }
        let old = old_ref.data();
        let new = new_ref.data();
        let mut bits = 0u16;
        let (mut child_diff_start, mut child_diff_end) = (0usize, 0usize);

        if flags.contains(ChangeFlags::ROLE_OR_FLAGS) {
            if old.role() != new.role() {
                bits |= UPD_STRUCTURE | UPD_SPOKEN | UPD_LABEL_SOURCE;
            }
            if old.is_hidden() != new.is_hidden() {
                bits |= UPD_STRUCTURE | UPD_SPOKEN;
                bits |= if new.is_hidden() {
                    UPD_HIDDEN_TRUE
                } else {
                    UPD_HIDDEN_FALSE
                };
            }
            if old.is_disabled() != new.is_disabled()
                || old.is_multiselectable() != new.is_multiselectable()
                || old.supports_action(Action::CustomAction)
                    != new.supports_action(Action::CustomAction)
            {
                bits |= UPD_SELF_ONLY;
            }
            if relevant_action_bits(old) != relevant_action_bits(new) {
                bits |= UPD_SELF_ONLY | UPD_SPOKEN;
            }
        }

        if flags.contains(ChangeFlags::CHILDREN) && old.children() != new.children() {
            bits |= UPD_STRUCTURE | UPD_SPOKEN | UPD_CHILDREN;
            let (s, e) = self.record_detached_from_diff(old.children(), new.children());
            child_diff_start = s;
            child_diff_end = e;
        }

        if flags.contains(ChangeFlags::TEXT_OR_VALUE)
            && (old.label() != new.label() || old.value() != new.value())
        {
            bits |= UPD_SPOKEN | UPD_LABEL_SOURCE;
        }

        if flags.contains(ChangeFlags::BOUNDS_OR_TRANSFORM) {
            if old.bounds() != new.bounds() {
                bits |= UPD_BOUNDS;
            }
            if !opt_affine_bits_eq(old.transform(), new.transform()) {
                bits |= UPD_TRANSFORM;
            }
        }

        // `UpdateKind::ScrolledOnly` omits diffing `NodeMore` and reports only
        // `BOUNDS_OR_TRANSFORM | NUMERIC_OR_SCROLL`; inspect `NodeMore` fields we read.
        let scrolled_only_flags = flags
            .contains(ChangeFlags::BOUNDS_OR_TRANSFORM.union(ChangeFlags::NUMERIC_OR_SCROLL));

        if flags.contains(ChangeFlags::SELECTION_OR_STATE) || scrolled_only_flags {
            if old.toggled().is_some() != new.toggled().is_some()
                || old.is_selected() != new.is_selected()
                || old.custom_actions() != new.custom_actions()
                || old.row_count() != new.row_count()
                || old.column_count() != new.column_count()
                || old.row_index() != new.row_index()
                || old.column_index() != new.column_index()
                || old.row_span() != new.row_span()
            {
                bits |= UPD_SELF_ONLY;
            }
            if old.position_in_set() != new.position_in_set()
                || old.size_of_set() != new.size_of_set()
                || old.column_span() != new.column_span()
            {
                bits |= UPD_SELF_ONLY | UPD_COLLECTION_ATTR;
            }
        }

        if flags.contains(ChangeFlags::RELATIONS_OR_META) || scrolled_only_flags {
            if old.labelled_by() != new.labelled_by() {
                bits |= UPD_SPOKEN;
            }
            if old.orientation() != new.orientation() {
                bits |= UPD_SELF_ONLY;
            }
            if old_ref.parent_id() != new_ref.parent_id() {
                bits |= UPD_STRUCTURE | UPD_SPOKEN | UPD_REPARENTED;
            }
        }

        if bits == 0 {
            return;
        }
        if old.role() == Role::TextRun || new.role() == Role::TextRun {
            bits |= UPD_TEXT_RUN_ROLE;
        }
        if !self.bump() {
            return;
        }
        let old_parent = old_ref.parent_and_index().map(|(p, i)| (p.id(), i));
        self.updated.push(UpdatedEntry {
            id: new_ref.id(),
            old_parent,
            bits,
            child_diff_start,
            child_diff_end,
        });
    }

    fn focus_moved(&mut self, _old_node: Option<&NodeRef<'_>>, _new_node: Option<&NodeRef<'_>>) {
        // Raw `A11yTree::focus_id()` is compared directly in `ensure_indexed` because `walk`
        // keys on `focus_id()` regardless of `is_host_focused` or `active_descendant`.
    }

    fn node_removed(&mut self, node: &NodeRef<'_>) {
        if self.full_rebuild || !self.bump() {
            return;
        }
        let old_parent = node.parent_and_index().map(|(p, i)| (p.id(), i));
        self.detached_children.extend_from_slice(node.data().children());
        self.removed.push(RemovedEntry {
            id: node.id(),
            old_parent,
            old_role: node.role(),
        });
    }
}

/// Forwards every [`BridgeChangeHandler`] callback to both `rune_a11y::android::Adapter`'s
/// handler and [`AndroidDelta`] without cloning nodes.
#[cfg(any(all(feature = "accessibility", target_os = "android"), test))]
pub(crate) struct TeeChangeHandler<'a, 'b, H: ?Sized> {
    inner: &'a mut H,
    collector: &'b mut AndroidDelta,
}

#[cfg(any(all(feature = "accessibility", target_os = "android"), test))]
impl<'a, 'b, H: BridgeChangeHandler + ?Sized> TeeChangeHandler<'a, 'b, H> {
    #[inline]
    pub(crate) fn new(inner: &'a mut H, collector: &'b mut AndroidDelta) -> Self {
        Self { inner, collector }
    }
}

#[cfg(any(all(feature = "accessibility", target_os = "android"), test))]
impl<H: BridgeChangeHandler + ?Sized> BridgeChangeHandler for TeeChangeHandler<'_, '_, H> {
    #[inline]
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.inner.node_added(node);
        self.collector.node_added(node);
    }

    #[inline]
    fn node_updated(&mut self, old_node: &NodeRef<'_>, new_node: &NodeRef<'_>, flags: ChangeFlags) {
        self.inner.node_updated(old_node, new_node, flags);
        self.collector.node_updated(old_node, new_node, flags);
    }

    #[inline]
    fn focus_moved(&mut self, old_node: Option<&NodeRef<'_>>, new_node: Option<&NodeRef<'_>>) {
        self.inner.focus_moved(old_node, new_node);
        self.collector.focus_moved(old_node, new_node);
    }

    #[inline]
    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.inner.node_removed(node);
        self.collector.node_removed(node);
    }
}

#[inline]
fn relevant_action_bits(node: &Node) -> u8 {
    u8::from(node.supports_action(Action::Focus))
        | (u8::from(node.supports_action(Action::Click)) << 1)
        | (u8::from(node.supports_action(Action::Increment) || node.supports_action(Action::Decrement))
            << 2)
}

#[inline]
pub(super) fn affine_bits_eq(a: Affine, b: Affine) -> bool {
    let ac = a.as_coeffs();
    let bc = b.as_coeffs();
    ac[0].to_bits() == bc[0].to_bits()
        && ac[1].to_bits() == bc[1].to_bits()
        && ac[2].to_bits() == bc[2].to_bits()
        && ac[3].to_bits() == bc[3].to_bits()
        && ac[4].to_bits() == bc[4].to_bits()
        && ac[5].to_bits() == bc[5].to_bits()
}

#[inline]
fn opt_affine_bits_eq(a: Option<&Affine>, b: Option<&Affine>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => affine_bits_eq(*x, *y),
        _ => false,
    }
}
