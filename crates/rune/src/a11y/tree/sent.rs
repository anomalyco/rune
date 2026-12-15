//! Compact metadata retained per sent AccessKit node (`A11yTree::sent`).
//!
//! AccessKit's platform adapter already owns the full `rune_a11y::Node` tree (labels, values,
//! per-character cluster/position/width vectors). Retaining only structural children, bounds,
//! rare scroll-rebuild/live metadata, and a 128-bit content fingerprint avoids duplicating every
//! node's heap payloads on the Rune side while preserving exact diffing and scroll updates.

use rune_a11y::{
    Affine, ListStyle, Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TextSelection,
};

use super::super::key_index::NodeIx;

mod hash;

pub(super) use hash::hash_node;

/// Rare metadata stored out-of-line so leaf and static nodes keep a compact inline footprint.
#[derive(Clone, Debug, PartialEq)]
struct SentRare {
    transform: Option<Affine>,
    text_selection: Option<TextSelection>,
    live_sig: u64,
    size_of_set: Option<NodeIx>,
    position_in_set: Option<NodeIx>,
    row_count: Option<NodeIx>,
    row_index: Option<NodeIx>,
    list_style: Option<ListStyle>,
    has_live_sig: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<SentRare>() <= 128);

impl SentRare {
    const EMPTY: Self = Self {
        transform: None,
        text_selection: None,
        live_sig: 0,
        size_of_set: None,
        position_in_set: None,
        row_count: None,
        row_index: None,
        list_style: None,
        has_live_sig: false,
    };

    #[inline]
    fn build(live_sig: Option<u64>, node: &AkNode) -> Self {
        let (has_live_sig, live_sig) = match live_sig {
            Some(s) => (true, s),
            None => (false, 0),
        };
        Self {
            transform: node.transform().copied(),
            text_selection: node.text_selection().copied(),
            live_sig,
            size_of_set: node.size_of_set().and_then(NodeIx::from_usize),
            position_in_set: node.position_in_set().and_then(NodeIx::from_usize),
            row_count: node.row_count().and_then(NodeIx::from_usize),
            row_index: node.row_index().and_then(NodeIx::from_usize),
            list_style: node.list_style(),
            has_live_sig,
        }
    }

    #[inline]
    fn from_node(live_sig: Option<u64>, node: &AkNode) -> Option<Box<Self>> {
        let rare = Self::build(live_sig, node);
        (!rare.is_empty()).then(|| Box::new(rare))
    }

    #[inline]
    fn is_empty(&self) -> bool {
        !self.has_live_sig
            && self.transform.is_none()
            && self.size_of_set.is_none()
            && self.position_in_set.is_none()
            && self.list_style.is_none()
            && self.row_count.is_none()
            && self.row_index.is_none()
            && self.text_selection.is_none()
    }
}

#[inline]
fn children_have_sub_nodes(children: &[AkId]) -> bool {
    children.iter().any(|&c| super::split_id(c).1 != 0)
}

/// Compact per-node metadata stored in [`super::A11yTree::sent`].
pub(super) struct Sent {
    pub(super) print: u64,
    pub(super) content_hash: [u64; 2],
    children: Box<[AkId]>,
    bounds: AkRect,
    rare: Option<Box<SentRare>>,
    pub(super) pass: u32,
    role: Role,
    has_bounds: bool,
    has_content_hash: bool,
    has_sub_nodes: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Sent>() <= 88);

impl Sent {
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(super) fn from_node(print: u64, pass: u32, live_sig: Option<u64>, node: &AkNode) -> Self {
        Self::from_node_lazy(print, pass, live_sig, node, true)
    }

    #[inline]
    pub(super) fn from_node_lazy(
        print: u64,
        pass: u32,
        live_sig: Option<u64>,
        node: &AkNode,
        compute_hash: bool,
    ) -> Self {
        let (has_bounds, bounds) = match node.bounds() {
            Some(b) => (true, b),
            None => (false, AkRect::default()),
        };
        let node_children = node.children();
        let mut sent = Self {
            print,
            content_hash: [0, 0],
            children: node_children.into(),
            bounds,
            rare: SentRare::from_node(live_sig, node),
            pass,
            role: node.role(),
            has_bounds,
            has_content_hash: false,
            has_sub_nodes: children_have_sub_nodes(node_children),
        };
        if compute_hash {
            sent.ensure_hashed(node);
        }
        sent
    }

    #[inline]
    pub(super) fn from_node_hashed(
        print: u64,
        pass: u32,
        live_sig: Option<u64>,
        node: &AkNode,
        content_hash: [u64; 2],
    ) -> Self {
        let (has_bounds, bounds) = match node.bounds() {
            Some(b) => (true, b),
            None => (false, AkRect::default()),
        };
        let node_children = node.children();
        Self {
            print,
            content_hash,
            children: node_children.into(),
            bounds,
            rare: SentRare::from_node(live_sig, node),
            pass,
            role: node.role(),
            has_bounds,
            has_content_hash: true,
            has_sub_nodes: children_have_sub_nodes(node_children),
        }
    }

    #[inline]
    pub(super) fn update_from_node(&mut self, print: u64, pass: u32, node: &AkNode) {
        self.update_from_node_lazy(print, pass, node, true);
    }

    #[inline]
    pub(super) fn update_from_node_lazy(
        &mut self,
        print: u64,
        pass: u32,
        node: &AkNode,
        compute_hash: bool,
    ) {
        self.update_common(print, pass, node);
        self.has_content_hash = false;
        if compute_hash {
            self.ensure_hashed(node);
        } else {
            self.content_hash = [0, 0];
        }
    }

    #[inline]
    pub(super) fn update_from_node_hashed(
        &mut self,
        print: u64,
        pass: u32,
        node: &AkNode,
        content_hash: [u64; 2],
    ) {
        self.update_common(print, pass, node);
        self.content_hash = content_hash;
        self.has_content_hash = true;
    }

    #[inline]
    fn update_common(&mut self, print: u64, pass: u32, node: &AkNode) {
        let live_sig = self.live_sig();
        self.print = print;
        self.pass = pass;
        self.role = node.role();
        let node_children = node.children();
        if self.children.as_ref() != node_children {
            self.children = node_children.into();
            self.has_sub_nodes = children_have_sub_nodes(node_children);
        }
        match node.bounds() {
            Some(b) => {
                self.has_bounds = true;
                self.bounds = b;
            }
            None => {
                self.has_bounds = false;
                self.bounds = AkRect::default();
            }
        }
        let next_rare = SentRare::build(live_sig, node);
        if next_rare.is_empty() {
            self.rare = None;
        } else if let Some(existing) = self.rare.as_mut() {
            **existing = next_rare;
        } else {
            self.rare = Some(Box::new(next_rare));
        }
    }

    #[inline]
    pub(super) fn ensure_hashed(&mut self, node: &AkNode) -> [u64; 2] {
        if !self.has_content_hash {
            self.content_hash = hash_node(node);
            self.has_content_hash = true;
        }
        self.content_hash
    }

    #[inline]
    pub(super) fn matches_hash(&self, hash: [u64; 2]) -> bool {
        self.has_content_hash && self.content_hash == hash
    }

    #[inline]
    pub(super) fn has_sub_nodes(&self) -> bool {
        self.has_sub_nodes
    }

    #[inline]
    pub(super) fn children(&self) -> &[AkId] {
        &self.children
    }

    #[inline]
    pub(super) fn bounds(&self) -> Option<AkRect> {
        self.has_bounds.then_some(self.bounds)
    }

    #[inline]
    pub(super) fn role(&self) -> Role {
        self.role
    }

    #[inline]
    pub(super) fn transform(&self) -> Option<&Affine> {
        self.rare.as_deref().and_then(|r| r.transform.as_ref())
    }

    #[inline]
    pub(super) fn live_sig(&self) -> Option<u64> {
        self.rare
            .as_deref()
            .and_then(|r| r.has_live_sig.then_some(r.live_sig))
    }

    #[inline]
    pub(super) fn set_live_sig(&mut self, sig: Option<u64>) {
        match sig {
            Some(s) => {
                let rare = self.rare.get_or_insert_with(|| Box::new(SentRare::EMPTY));
                rare.live_sig = s;
                rare.has_live_sig = true;
            }
            None => {
                if let Some(rare) = self.rare.as_mut() {
                    rare.live_sig = 0;
                    rare.has_live_sig = false;
                    if rare.is_empty() {
                        self.rare = None;
                    }
                }
            }
        }
    }

    #[inline]
    pub(super) fn text_selection(&self) -> Option<&TextSelection> {
        self.rare.as_deref().and_then(|r| r.text_selection.as_ref())
    }

    /// Whether walk-derived non-transform rare metadata matches `node`.
    #[inline]
    pub(super) fn same_rare_non_transform(&self, node: &AkNode) -> bool {
        let (size, pos, rows, row, list_style, sel) = match self.rare.as_deref() {
            Some(r) => (
                r.size_of_set,
                r.position_in_set,
                r.row_count,
                r.row_index,
                r.list_style,
                r.text_selection,
            ),
            None => (None, None, None, None, None, None),
        };
        size == node.size_of_set().and_then(NodeIx::from_usize)
            && pos == node.position_in_set().and_then(NodeIx::from_usize)
            && rows == node.row_count().and_then(NodeIx::from_usize)
            && row == node.row_index().and_then(NodeIx::from_usize)
            && list_style == node.list_style()
            && sel == node.text_selection().copied()
    }

    /// Whether `node` matches this retained content hash after substituting `self`'s prior
    /// bounds and transform (returns `false` when no content hash was retained).
    pub(super) fn matches_node_ignoring_geometry(&self, node: &AkNode) -> bool {
        if !self.has_content_hash {
            return false;
        }
        let mut patched = node.clone();
        match self.bounds() {
            Some(b) => patched.set_bounds(b),
            None => patched.clear_bounds(),
        }
        match self.transform() {
            Some(&t) => patched.set_transform(t),
            None => patched.clear_transform(),
        }
        self.matches_hash(hash_node(&patched))
    }

    /// Re-attaches walk-derived set/table/selection attributes onto a rebuilt element node.
    #[inline]
    pub(super) fn apply_scroll_attrs(&self, built: &mut AkNode) {
        if let Some(r) = self.rare.as_deref() {
            if let Some(size) = r.size_of_set {
                built.set_size_of_set(size.get());
            }
            if let Some(pos) = r.position_in_set {
                built.set_position_in_set(pos.get());
            }
            if let Some(ls) = r.list_style {
                built.set_list_style(ls);
            }
            if let Some(rows) = r.row_count {
                built.set_row_count(rows.get());
            }
            if let Some(row) = r.row_index {
                built.set_row_index(row.get());
            }
            if built.text_selection().is_none()
                && let Some(sel) = r.text_selection
            {
                built.set_text_selection(sel);
            }
        }
    }

    /// Re-attaches retained children and walk-derived attributes onto a rebuilt element node.
    #[inline]
    pub(super) fn apply_scroll_extras(&self, built: &mut AkNode) {
        built.set_children(self.children.to_vec());
        self.apply_scroll_attrs(built);
    }

    /// Heap bytes owned by this compact record (excluding the enclosing `HashMap` table slot).
    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.children
            .len()
            .saturating_mul(std::mem::size_of::<AkId>())
            .saturating_add(if self.rare.is_some() {
                std::mem::size_of::<SentRare>()
            } else {
                0
            })
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn has_content_hash(&self) -> bool {
        self.has_content_hash
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn matches_node(&self, node: &AkNode) -> bool {
        self.matches_hash(hash_node(node))
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn rare_ptr(&self) -> Option<*const ()> {
        self.rare
            .as_deref()
            .map(|r| std::ptr::from_ref(r).cast::<()>())
    }

    #[cfg(test)]
    pub(super) const fn rare_size() -> usize {
        std::mem::size_of::<SentRare>()
    }
}

#[cfg(test)]
#[path = "sent_tests.rs"]
mod tests;
