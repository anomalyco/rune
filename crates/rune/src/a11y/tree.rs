//! The runtime's elements as an AccessKit tree, built only while an assistive client listens
//! (`Runtime::a11y_activate`). A turn that changed nothing the tree reads costs one stamp
//! comparison. Otherwise one walk over the elements finds the tree's nodes and a fingerprint of
//! everything each node shows (its own state, its children, the text a reader names it by);
//! only the nodes whose fingerprint moved are built and sent.
//!
//! Bounds are the elements' drawn boxes in points under a root that scales them to physical
//! pixels. A scroll viewport carries its offset as its own transform, so scrolling changes one
//! node, not every row under it.

use accesskit::{Affine, Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TreeId, TreeInfo, TreeUpdate};
use rune_motion::NodeId;

use crate::runtime::{HashMap, RuntimeCore};

/// The window or overlay itself.
pub(super) const ROOT: AkId = AkId(1);
/// The help tooltip Rune draws, when one shows.
const TOOLTIP: AkId = AkId(2);
/// `Tx::announce`'s live region.
const ANNOUNCER: AkId = AkId(3);
/// Bits under an element's id for the nodes it owns: its text's lines, links and named inline
/// icons.
const SUB: u32 = 16;
pub(super) const LINK_BASE: u64 = 0x8000;
pub(super) const BLOCK_BASE: u64 = 0xD000;
pub(super) const ICON_BASE: u64 = 0xF000;
pub(super) const LINES_BOX_CLASS: &str = "\x1frune-lines";
pub(super) const LINE_CLASS: &str = "\x1frune-line";

pub(super) fn element_id(id: NodeId) -> AkId { AkId(id.0 << SUB) }
pub(super) fn line_id(id: NodeId, line: usize) -> AkId { AkId((id.0 << SUB) | (1 + line as u64).min(LINK_BASE - 2)) }
pub(super) fn lines_box_id(id: NodeId) -> AkId { AkId((id.0 << SUB) | (LINK_BASE - 1)) }
pub(super) fn drawn_line_id(id: NodeId, line: usize) -> AkId { AkId((id.0 << SUB) | (1 + line as u64).min(LINK_BASE - 2)) }
pub(super) fn link_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (LINK_BASE + k as u64).min(BLOCK_BASE - 1)) }
/// A rich-text block container (such as a `Block::Heading` wrapper around its `TextRun`s).
pub(super) fn block_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (BLOCK_BASE + k as u64).min(ICON_BASE - 1)) }
/// A named inline icon (`InlineIcon::label`), by its pill's index.
pub(super) fn icon_id(id: NodeId, k: usize) -> AkId { AkId((id.0 << SUB) | (ICON_BASE + k as u64).min((1 << SUB) - 1)) }
/// The runtime node an AccessKit id names, and which of its own nodes: 0 the element, a line
/// `1..LINK_BASE`, a link `LINK_BASE..BLOCK_BASE`, a block `BLOCK_BASE..ICON_BASE`, a named inline icon from `ICON_BASE`.
pub(super) fn split_id(id: AkId) -> (NodeId, u64) { (NodeId(id.0 >> SUB), id.0 & ((1 << SUB) - 1)) }
pub(super) fn sub_link(sub: u64) -> Option<usize> { (LINK_BASE..BLOCK_BASE).contains(&sub).then(|| (sub - LINK_BASE) as usize) }

/// What a tree update read last time: when none of it moved, nothing it builds can have.
#[derive(Clone, PartialEq, Default)]
struct Stamp {
    commits: u64,
    live_texts: u64,
    scrolls: u64,
    text_fills: u64,
    text_settled: u64,
    focus: u64,
    caret_sel: u64,
    animating: bool,
    viewport: (u32, u32, u32),
    name: u64,
    tooltip: u64,
    announced: u32,
}

/// An activated tree: what the platform adapter holds, to diff the next update against.
#[derive(Default)]
pub(crate) struct A11yTree {
    /// Each node as last sent: its fingerprint, the update that last saw it, and the node.
    sent: HashMap<u64, Sent>,
    /// Counts updates, to find nodes an update no longer has.
    pass: u32,
    /// The last walk's scroll viewports (node index and place), which a turn that only
    /// scrolled rebuilds alone.
    scrollers: Vec<(usize, Walk)>,
    /// The last walk's long fields, whose `lines_box_id` containers rebuild on scroll or lazy fill
    /// without rebuilding the field node or copying its value.
    long_fields: Vec<usize>,
    stamp: Option<Stamp>,
    /// The next update must hold the whole tree (activation, or the adapter asked again).
    full: bool,
    /// First activation found the runtime out of date (or unbuilt), so one covered wake must
    /// build the view once to make the initial tree current.
    activation_build: bool,
    /// The last whole tree held back the announcer's words: an adapter raises no events for the
    /// tree it starts from, so words said as a reader attached (a request arriving as it starts)
    /// would never be spoken. The next update sends them as a change.
    held: bool,
    /// The root's name when the runtime has no window title (an overlay's name).
    pub(crate) name: String,
    /// What the last update changed, beyond what AccessKit announces itself.
    changes: Changes,
    /// Live roots hidden by an open modal or muted on return until their spoken content changes.
    live_modal: HashMap<u64, ModalLive>,
}

/// A live region temporarily suppressed across a modal open/close cycle so platform adapters do
/// not re-announce unchanged text when background nodes return to the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModalLive {
    /// Currently pruned behind an open modal; holds the spoken-content signature last sent.
    Hidden(u64),
    /// Returned unchanged after the modal closed; sent with `Live::Off` until its signature moves.
    Muted(u64),
}

impl A11yTree {
    pub(crate) fn rest(&mut self) {
        let cap = (self.sent.len().saturating_mul(2)).max(64);
        if self.sent.capacity() > cap { self.sent.shrink_to(cap); }
        let sc = (self.scrollers.len().saturating_mul(2)).max(16);
        if self.scrollers.capacity() > sc { self.scrollers.shrink_to(sc); }
        let lf = (self.long_fields.len().saturating_mul(2)).max(16);
        if self.long_fields.capacity() > lf { self.long_fields.shrink_to(lf); }
        let lm = (self.live_modal.len().saturating_mul(2)).max(16);
        if self.live_modal.capacity() > lm { self.live_modal.shrink_to(lm); }
    }

    pub(super) fn is_live_muted(&self, id: AkId) -> bool {
        matches!(self.live_modal.get(&id.0), Some(ModalLive::Muted(_)))
    }

    fn sync_modal_live(&mut self, found: &Found, full: bool) {
        if full {
            self.live_modal.clear();
            for &(id, sig) in &found.modal_hidden_live {
                self.live_modal.insert(id, ModalLive::Hidden(sig));
            }
            return;
        }
        let mut keep = rustc_hash::FxHashSet::default();
        for &(id, _) in &found.modal_hidden_live {
            match self.live_modal.get(&id).copied() {
                Some(ModalLive::Hidden(_)) => { keep.insert(id); }
                Some(ModalLive::Muted(sig)) => {
                    self.live_modal.insert(id, ModalLive::Hidden(sig));
                    keep.insert(id);
                }
                None => {
                    if let Some(prev_sig) = self.sent.get(&id).and_then(|s| s.live_sig) {
                        self.live_modal.insert(id, ModalLive::Hidden(prev_sig));
                        keep.insert(id);
                    }
                }
            }
        }
        for s in &found.slots {
            let id = s.id.0;
            let Some(entry) = self.live_modal.get(&id).copied() else { continue };
            let Some(cur_sig) = s.live_sig else { continue };
            match entry {
                ModalLive::Hidden(prev_sig) if cur_sig == prev_sig && !self.sent.contains_key(&id) => {
                    self.live_modal.insert(id, ModalLive::Muted(prev_sig));
                    keep.insert(id);
                }
                ModalLive::Muted(prev_sig) if cur_sig == prev_sig => {
                    keep.insert(id);
                }
                _ => {}
            }
        }
        self.live_modal.retain(|id, _| keep.contains(id));
    }
}

/// What an update changed that AccessKit's platform adapters don't announce: nodes added,
/// removed or reordered, and boxes that moved (a scroll). Windows hosts raise WinEvents for
/// them, so tools waiting on a reaction to their input see one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    pub(crate) structure: bool,
    pub(crate) moved: bool,
}

struct Sent {
    print: u64,
    pass: u32,
    live_sig: Option<u64>,
    node: AkNode,
}

/// One element's place while a tree builds.
#[derive(Clone, Copy, Default)]
pub(super) struct Walk {
    /// Index into the walk's slots of the nearest ancestor in the tree (0: the root).
    slot: usize,
    /// Left out with everything inside it for a non-modal reason (hidden, exiting, secure, ...).
    gone: bool,
    /// Left out solely because an open modal sits above it.
    modal_gone: bool,
    /// How far the scroll viewports above carried it, x and y in points: added back so its
    /// bounds stay in its viewport's content space.
    pub(super) shift: [f32; 2],
    /// Inside a scroll viewport, so it can be scrolled into view.
    pub(super) scrolled: bool,
    /// Vertical window-space clip band from clipping/scrolling ancestors, for a long field's
    /// drawn-line geometry.
    pub(super) clip_y: [f32; 2],
    /// Inside a secure ancestor: descendants are omitted so a secure container never leaks its
    /// children's text into the tree.
    secure: bool,
    /// Inside a live, enabled, allowed ancestor with `El::on_a11y_action`.
    pub(super) delegated_a11y: bool,
}

/// A node the walk found: the element it is (`None` for the root), where it is, and its
/// fingerprint.
struct Slot {
    id: AkId,
    element: Option<usize>,
    walk: Walk,
    role: Role,
    print: u64,
    live_sig: Option<u64>,
    /// A set size an item's `El::position_in_set` gave this container, paired with the item's
    /// hierarchical level (`u32::MAX` when unset) so deeper items in a flat tree do not replace
    /// the top level's size.
    set_size: Option<(usize, u32)>,
}

/// What a walk found: every node, each node's element children in order, and the focus.
struct Found {
    slots: Vec<Slot>,
    /// (parent slot, child id) in tree order.
    kids: Vec<(usize, AkId)>,
    focus: AkId,
    scrollers: Vec<(usize, Walk)>,
    long_fields: Vec<(usize, Walk, u64)>,
    /// Live roots omitted solely because an open modal hides them: `(ak_id, live_sig)`.
    modal_hidden_live: Vec<(u64, u64)>,
}

#[cfg(test)]
thread_local! {
    /// Every test update checks the sent tree against a whole build; the cost bench doesn't.
    pub(super) static CHECK_SENT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

pub(super) fn hash_str(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    s.hash(&mut h);
    h.finish()
}

/// Folds `v` into `h`, order-sensitively.
pub(super) fn mix(h: u64, v: u64) -> u64 { (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95) }

pub(super) fn round(v: f32) -> f64 { (f64::from(v) * 32.0).round() / 32.0 }

pub(super) fn rect(r: [f32; 4], shift: [f32; 2]) -> AkRect {
    let (x, y) = (round(r[0] + shift[0]), round(r[1] + shift[1]));
    AkRect { x0: x, y0: y, x1: x + round(r[2].max(0.0)), y1: y + round(r[3].max(0.0)) }
}

impl RuntimeCore {
    /// An assistive client asked for this surface's tree: the next update holds all of it.
    /// On the first activation while the last frame is out of date or unbuilt, record that one
    /// covered wake must build the view once so the initial tree is current.
    pub(crate) fn a11y_activate(&mut self, name: &str) {
        let first = self.host.a11y().is_none();
        let stale = self.needs_commit() || self.commit.commits == 0;
        let tree = self.host.a11y_or_insert();
        tree.full = true;
        tree.stamp = None;
        if first && stale { tree.activation_build = true; }
        name.clone_into(&mut tree.name);
    }

    /// Whether first activation still owes one view build while covered.
    pub(crate) fn a11y_activation_build_pending(&self) -> bool {
        self.host.a11y().is_some_and(|t| t.activation_build)
    }

    /// Clears the first-activation covered-build debt once a frame has committed.
    pub(crate) fn clear_a11y_activation_build(&mut self) {
        if let Some(tree) = self.host.a11y_mut() {
            tree.activation_build = false;
        }
    }

    /// Nobody listens any more: drop the tree and stop building it.
    pub(crate) fn a11y_deactivate(&mut self) { self.host.a11y_deactivate(); }

    /// Whether live region `id` is temporarily muted after returning unchanged from behind a modal.
    pub(super) fn a11y_live_muted(&self, id: AkId) -> bool {
        self.host.a11y().is_some_and(|t| t.is_live_muted(id))
    }

    /// What the last update changed that AccessKit doesn't announce.
    #[cfg_attr(not(all(feature = "accessibility", target_os = "windows")), allow(dead_code))]
    pub(crate) fn a11y_changes(&self) -> Changes { self.host.a11y().map_or_else(Changes::default, |t| t.changes) }

    /// The update to send the adapter, when the tree is active and something it shows changed
    /// since the last one. `None` before the first frame has laid anything out.
    pub(crate) fn a11y_update(&mut self) -> Option<TreeUpdate> {
        if self.host.a11y().is_none() || self.paint.drawn.len() != self.tree.nodes.len() || self.tree.nodes.is_empty() { return None; }
        let stamp = self.a11y_stamp();
        let tree = self.host.a11y()?;
        if !tree.full && !tree.held && tree.stamp.as_ref() == Some(&stamp) { return None; }
        // Only scrolled or lazily shaped waiting paragraphs: rows keep their bounds in their
        // viewport's content space, so only scroll viewports and long fields' drawn-line
        // containers change, with zero work proportional to a field's full text.
        let scrolled_only = !tree.full && !self.tree.has_sticky()
            && tree.stamp.as_ref().is_some_and(|s| Stamp { scrolls: stamp.scrolls, text_fills: stamp.text_fills, ..s.clone() } == stamp);
        let update = if scrolled_only {
            self.a11y_scrolled(stamp)?
        } else {
            let mut found = self.a11y_walk();
            let hold = self.host.a11y()?.full && self.host.announcement.recent();
            let tree = self.host.a11y_mut()?;
            let full = tree.full;
            // Held words go out with the root, whose node carries the announcer.
            let held = tree.held;
            tree.sync_modal_live(&found, full);
            for s in &mut found.slots {
                if tree.is_live_muted(s.id) { s.print = mix(s.print, 1); }
            }
            let tree = self.host.a11y()?;
            let changed: Vec<bool> = found.slots.iter().enumerate()
                .map(|(k, s)| full || (held && k == 0) || tree.sent.get(&s.id.0).is_none_or(|old| old.print != s.print)).collect();
            let mut nodes = self.a11y_build(&found, &changed, &tree.name, hold);
            let mut kept_boxes: Vec<AkId> = Vec::new();
            for &(i, w, box_print) in &found.long_fields {
                let box_id = lines_box_id(self.tree.nodes[i].id);
                if full || tree.sent.get(&box_id.0).is_none_or(|old| old.print != box_print) {
                    for (id, node) in self.a11y_build_lines_box(i, &w) {
                        nodes.push((id, node, box_print));
                    }
                } else {
                    kept_boxes.push(box_id);
                }
            }
            if hold { self.commit.dirty = true; }
            let tree = self.host.a11y_mut()?;
            tree.stamp = Some(stamp);
            tree.full = false;
            tree.held = hold;
            tree.pass = tree.pass.wrapping_add(1);
            let pass = tree.pass;
            for s in &found.slots {
                if let Some(old) = tree.sent.get_mut(&s.id.0) { old.pass = pass; }
            }
            let mut out = Vec::with_capacity(nodes.len());
            let (mut structure, mut moved) = (false, false);
            for (id, node, print) in nodes {
                // A text's lines and links come and go with it, and carry its fingerprint.
                match tree.sent.get_mut(&id.0) {
                    Some(old) => {
                        structure |= old.node.children() != node.children();
                        moved |= old.node.bounds() != node.bounds() || old.node.transform() != node.transform();
                        old.pass = pass;
                        old.print = print;
                        old.node = node.clone();
                    }
                    None => {
                        structure = true;
                        tree.sent.insert(id.0, Sent { print, pass, live_sig: None, node: node.clone() });
                    }
                }
                out.push((id, node));
            }
            for s in &found.slots {
                if let Some(old) = tree.sent.get_mut(&s.id.0) { old.live_sig = s.live_sig; }
            }
            // Lines, block wrappers and links of unchanged texts stay: mark them seen.
            for s in found.slots.iter().zip(&changed).filter(|(_, c)| !**c).map(|(s, _)| s) {
                let mut stack: Vec<u64> = tree.sent.get(&s.id.0)
                    .map(|o| o.node.children().iter().map(|c| c.0).filter(|&k| split_id(AkId(k)).1 != 0).collect())
                    .unwrap_or_default();
                while let Some(k) = stack.pop() {
                    if let Some(old) = tree.sent.get_mut(&k) {
                        old.pass = pass;
                        stack.extend(old.node.children().iter().map(|c| c.0).filter(|&c| split_id(AkId(c)).1 != 0));
                    }
                }
            }
            for box_id in kept_boxes {
                let line_kids: Vec<u64> = tree.sent.get(&box_id.0).map(|o| o.node.children().iter().map(|c| c.0).collect()).unwrap_or_default();
                if let Some(old) = tree.sent.get_mut(&box_id.0) { old.pass = pass; }
                for k in line_kids {
                    if let Some(old) = tree.sent.get_mut(&k) { old.pass = pass; }
                }
            }
            let before = tree.sent.len();
            tree.sent.retain(|_, s| s.pass == pass);
            structure |= tree.sent.len() != before;
            tree.changes = Changes { structure, moved };
            tree.scrollers = found.scrollers;
            tree.long_fields = found.long_fields.iter().map(|&(i, _, _)| i).collect();
            TreeUpdate { nodes: out, tree: full.then(|| self.a11y_info()), tree_id: TreeId::ROOT, focus: found.focus }
        };
        #[cfg(test)]
        self.a11y_check_sent();
        Some(update)
    }

    /// Tests: what was sent is what a whole build gives now.
    #[cfg(test)]
    fn a11y_check_sent(&self) {
        if !CHECK_SENT.get() { return; }
        let Some(tree) = self.host.a11y() else { return };
        let whole = self.accessibility_tree();
        assert_eq!(whole.nodes.len(), tree.sent.len(), "the sent tree has the whole tree's nodes");
        for (id, node) in &whole.nodes {
            let sent = tree.sent.get(&id.0).map(|s| &s.node);
            assert_eq!(sent, Some(node), "node {id:?} changed without its fingerprint");
        }
    }

    /// A turn that only scrolled or filled waiting paragraphs: rebuilds the scroll viewports and
    /// any affected long field's `lines_box_id` container alone, never the field or its value.
    fn a11y_scrolled(&mut self, stamp: Stamp) -> Option<TreeUpdate> {
        let scrollers = std::mem::take(&mut self.host.a11y_mut()?.scrollers);
        let long_fields = std::mem::take(&mut self.host.a11y_mut()?.long_fields);
        let mut changed = Vec::new();
        let (mut structure, mut moved) = (false, false);
        for &(i, w) in &scrollers {
            let Some(role) = self.a11y_role(i) else { continue };
            let mut node = self.a11y_node(i, role, &w);
            let id = element_id(self.tree.nodes[i].id);
            let tree = self.host.a11y_mut()?;
            let Some(old) = tree.sent.get_mut(&id.0) else { continue };
            node.set_children(old.node.children().to_vec());
            if let Some(size) = old.node.size_of_set() { node.set_size_of_set(size); }
            if let Some(ls) = old.node.list_style() { node.set_list_style(ls); }
            if let Some(rows) = old.node.row_count() { node.set_row_count(rows); }
            if let Some(row) = old.node.row_index() { node.set_row_index(row); }
            if old.node != node {
                moved = true;
                changed.push((id, node.clone()));
                old.node = node;
            }
            // Its fingerprint no longer matches what was sent: the next walk rebuilds it.
            old.print = old.print.wrapping_add(1);
        }
        for &i in &long_fields {
            if i >= self.tree.nodes.len() || !self.a11y_uses_long_field(i) { continue; }
            let w = self.a11y_walk_at(i);
            let box_print = self.a11y_lines_box_print(i, &w);
            let box_id = lines_box_id(self.tree.nodes[i].id);
            let same = self.host.a11y().is_some_and(|t| t.sent.get(&box_id.0).is_some_and(|o| o.print == box_print));
            if same { continue; }
            let built = self.a11y_build_lines_box(i, &w);
            let Some(tree) = self.host.a11y_mut() else { break };
            let old_kids: Vec<AkId> = tree.sent.get(&box_id.0).map(|o| o.node.children().to_vec()).unwrap_or_default();
            let new_kids: Vec<AkId> = built.first().map(|(_, b)| b.children().to_vec()).unwrap_or_default();
            for old_kid in old_kids {
                if !new_kids.contains(&old_kid) {
                    tree.sent.remove(&old_kid.0);
                    structure = true;
                }
            }
            let pass = tree.pass;
            for (id, node) in built {
                match tree.sent.get_mut(&id.0) {
                    Some(old) => {
                        if old.node != node {
                            structure |= old.node.children() != node.children();
                            moved |= old.node.bounds() != node.bounds();
                            changed.push((id, node.clone()));
                            old.node = node;
                        }
                        old.print = box_print;
                        old.pass = pass;
                    }
                    None => {
                        structure = true;
                        tree.sent.insert(id.0, Sent { print: box_print, pass, live_sig: None, node: node.clone() });
                        changed.push((id, node));
                    }
                }
            }
        }
        let tree = self.host.a11y_mut()?;
        tree.scrollers = scrollers;
        tree.long_fields = long_fields;
        tree.stamp = Some(stamp);
        tree.changes = Changes { structure, moved };
        let focus = self.a11y_focus_now();
        Some(TreeUpdate { nodes: changed, tree: None, tree_id: TreeId::ROOT, focus })
    }

    fn a11y_walk_at(&self, i: usize) -> Walk {
        let mut ancs = Vec::new();
        let mut cur = self.tree.nodes[i].parent;
        while let Some(p) = cur {
            ancs.push(p);
            cur = self.tree.nodes[p].parent;
        }
        let mut w = Walk { clip_y: [0.0, self.viewport.1], ..Walk::default() };
        for p in ancs.into_iter().rev() {
            let pn = &self.tree.nodes[p];
            if !self.allowed(p) || self.subtree_exiting(p) {
                w.delegated_a11y = false;
            } else if !pn.a11y.disabled && pn.handlers.get().is_some_and(|h| h.on_a11y_action.is_some()) {
                w.delegated_a11y = true;
            }
            if pn.vis.clip.is_some() || pn.scroll.is_some() {
                let pr = self.paint.drawn[p];
                w.clip_y = [w.clip_y[0].max(pr[1]), w.clip_y[1].min(pr[1] + pr[3].max(0.0))];
            }
            if let Some(st) = self.scroll.scrolls.get(&pn.id) {
                let [x, y] = self.content_to_window(p, [st.drawn_x, st.drawn.y()]);
                w.shift = [w.shift[0] + x, w.shift[1] + y];
                w.scrolled = true;
            }
        }
        w
    }

    /// The node holding keyboard focus, when it is in the sent tree.
    fn a11y_focus_now(&self) -> AkId {
        let Some(i) = self.focused_index() else { return ROOT };
        let n = &self.tree.nodes[i];
        let id = self.link_focus().filter(|&k| n.text.as_ref().is_some_and(|t| k < t.cold.links.len()))
            .map_or(element_id(n.id), |k| link_id(n.id, k));
        let sent = self.host.a11y().is_some_and(|t| t.sent.contains_key(&id.0));
        if sent { id } else { ROOT }
    }

    /// The whole tree now, whether or not a client listens: `--tree` and tests read it.
    pub fn accessibility_tree(&self) -> TreeUpdate {
        let found = self.a11y_walk();
        let name = self.host.a11y().map_or("", |t| t.name.as_str());
        let mut nodes: Vec<(AkId, AkNode)> = self.a11y_build(&found, &vec![true; found.slots.len()], name, false).into_iter().map(|(id, n, _)| (id, n)).collect();
        for &(i, w, _) in &found.long_fields {
            nodes.extend(self.a11y_build_lines_box(i, &w));
        }
        TreeUpdate { nodes, tree: Some(self.a11y_info()), tree_id: TreeId::ROOT, focus: found.focus }
    }

    /// [`Runtime::accessibility_tree`] as nested JSON, as `--tree` writes it under
    /// `"accessibility"`: each node's role, key, name, value, states, actions and bounds in
    /// window points. Tests assert on it.
    pub fn accessibility_json(&self) -> serde_json::Value {
        crate::a11y::dump::json(&self.accessibility_tree(), false)
    }

    fn a11y_info(&self) -> TreeInfo {
        TreeInfo { root: ROOT, toolkit_name: Some("Rune".into()), toolkit_version: Some(env!("CARGO_PKG_VERSION").into()) }
    }

    fn a11y_stamp(&self) -> Stamp {
        let mut scrolls = 0u64;
        for (id, s) in &self.scroll.scrolls {
            scrolls = scrolls.wrapping_add(id.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (s.drawn_x.to_bits() as u64) << 32 ^ s.drawn.y().to_bits() as u64);
        }
        let mut text_fills = 0u64;
        let mut text_settled = 0u64;
        for (idx, n) in self.tree.nodes.iter().enumerate() {
            if n.is_secure() { continue; }
            if let Some(tl) = &n.text_layout {
                if n.input.is_some() {
                    text_fills = mix(text_fills, tl.address() as u64);
                }
                if let crate::text::TextLayout::Paragraphs(p) = tl {
                    text_settled = mix(mix(text_settled, n.id.0), u64::from(p.waiting()));
                }
            } else if n.text.as_deref().is_some_and(|t| t.positioned().is_some()) {
                let d = self.paint.drawn[idx];
                let z = self.paint.drawn_scale.get(idx).copied().unwrap_or(1.0);
                text_settled = mix(
                    mix(text_settled, n.id.0),
                    mix(u64::from(z.to_bits()), u64::from(d[2].to_bits()) ^ (u64::from(d[3].to_bits()) << 32)),
                );
            }
        }
        let focus = self.kbd.focus.path().map_or(0, hash_str) ^ self.link_focus().map_or(0, |k| k as u64 + 1) << 48;
        let caret_sel = self.caret_browse_endpoints().map_or(0, |(h, ai, a, fi, f)| {
            mix(mix(mix(mix(self.tree.nodes[h].id.0, self.tree.nodes[ai].id.0), a as u64), self.tree.nodes[fi].id.0), f as u64)
        });
        Stamp {
            commits: self.commit.commits,
            live_texts: self.frame.live_text_gen,
            scrolls,
            text_fills,
            text_settled,
            focus,
            caret_sel,
            animating: self.animating,
            viewport: (self.viewport.0.to_bits(), self.viewport.1.to_bits(), self.env.scale.to_bits()),
            name: self.host.window_title.current().map_or(0, hash_str),
            tooltip: self.help_tooltip().map_or(0, |(t, r)| mix(hash_str(t), r[0].to_bits() as u64 ^ (r[1].to_bits() as u64) << 32)),
            announced: self.host.announcement.said(),
        }
    }

    /// Whether node `i`, inside the control at `slot`, would only say again what that control
    /// says: a text its name already holds, or a nameless part. Chromium makes a button's or a
    /// link's content one leaf; a reader moving item by item would hear its words twice. What
    /// adds words, or takes a press or focus, stays.
    fn a11y_repeats_control(&self, i: usize, slot: &Slot, spoken: &mut rustc_hash::FxHashMap<usize, Option<String>>) -> bool {
        let Some(c) = slot.element.filter(|_| crate::a11y::roles::leaf_control(slot.role)) else { return false };
        let n = &self.tree.nodes[i];
        if n.is_secure() || n.input.is_some() || self.can_focus(i) || n.handlers.get().is_some_and(|h| h.has_primary()) { return false; }
        let Some(name) = spoken.entry(c).or_insert_with(|| self.a11y_control_words(c, slot.role)).as_deref() else { return false };
        match n.text.as_deref() {
            Some(t) => {
                let spoken = super::text::spoken_text(t);
                let words = spoken.trim();
                let named_icon = t.cold.pills.iter().any(|p| p.bare.as_deref().is_some_and(|b| b.replace.is_none() && b.label.is_some()));
                !words.is_empty() && t.cold.links.is_empty() && !named_icon && name.contains(words)
            }
            None => n.label.as_deref().is_none_or(|l| l.trim().is_empty() || name.contains(l.trim())) && n.vis.grid.is_none(),
        }
    }

    /// What control `c` says as its name, when the tree doesn't need its content to say it
    /// (AccessKit names an unlabelled button from the texts inside it, so those stay).
    fn a11y_control_words(&self, c: usize, role: Role) -> Option<String> {
        let n = &self.tree.nodes[c];
        if n.is_secure() { return None; }
        n.label.as_deref().filter(|l| !l.trim().is_empty()).map(str::to_owned)
            .or_else(|| n.a11y.more.as_deref().and_then(|m| m.labelled_by.as_deref()).and_then(|k| self.a11y_keyed(c, k)).map(|j| self.a11y_words(j)))
            .or_else(|| crate::a11y::roles::named_from_content(role).then(|| self.a11y_words(c)))
            .filter(|w| !w.trim().is_empty())
            .or_else(|| {
                (n.text.is_none() && self.a11y_content_name(c).is_empty())
                    .then(|| self.a11y_help_name(c).map(std::borrow::Cow::into_owned))
                    .flatten()
            })
    }

    /// One pass over the elements: which are nodes, where they sit, and their fingerprints.
    fn a11y_walk(&self) -> Found {
        let n_nodes = self.tree.nodes.len();
        let mut slots = Vec::with_capacity(n_nodes / 2 + 2);
        let root_walk = Walk { clip_y: [0.0, self.viewport.1], ..Walk::default() };
        slots.push(Slot { id: ROOT, element: None, walk: root_walk, role: Role::Window, print: 0, live_sig: None, set_size: None });
        let mut kids = Vec::with_capacity(n_nodes / 2 + 2);
        let mut walk = vec![root_walk; n_nodes];
        let mut scrollers = Vec::new();
        let mut long_fields = Vec::new();
        let mut modal_hidden_live = Vec::new();
        let mut focus = ROOT;
        let focused = self.focused_index();
        let content = self.a11y_content_prints();
        let mut spoken = rustc_hash::FxHashMap::default();
        // Behind an open modal the tree holds the modal, its ancestors, and (for an anchored
        // popup modal such as a menu or listbox) its anchor trigger and enclosing modal context.
        let modal_mask = self.a11y_modal_mask();
        for i in 0..n_nodes {
            let n = &self.tree.nodes[i];
            let up = n.parent.map_or(root_walk, |p| walk[p]);
            let mut w = Walk { slot: up.slot, gone: up.gone || up.secure, modal_gone: up.modal_gone, shift: up.shift, scrolled: up.scrolled, clip_y: up.clip_y, secure: up.secure || n.is_secure(), delegated_a11y: up.delegated_a11y };
            if let Some(p) = n.parent {
                let pn = &self.tree.nodes[p];
                if !self.allowed(p) || self.subtree_exiting(p) {
                    w.delegated_a11y = false;
                } else if !pn.a11y.disabled && pn.handlers.get().is_some_and(|h| h.on_a11y_action.is_some()) {
                    w.delegated_a11y = true;
                }
                if pn.vis.clip.is_some() || pn.scroll.is_some() {
                    let pr = self.paint.drawn[p];
                    w.clip_y = [w.clip_y[0].max(pr[1]), w.clip_y[1].min(pr[1] + pr[3].max(0.0))];
                }
                if let Some(st) = self.scroll.scrolls.get(&pn.id) {
                    let [x, y] = self.content_to_window(p, [st.drawn_x, st.drawn.y()]);
                    w.shift = [w.shift[0] + x, w.shift[1] + y];
                    w.scrolled = true;
                }
            }
            if !w.gone {
                w.gone = n.is_moved_stub() || n.a11y.hidden || n.vis.opacity <= 0.01 || self.is_exiting(n.id)
                    || !self.scene.contains(n.id)
                    || crate::runtime::is_elided_inline_child(&self.tree.nodes, i);
            }
            if !w.gone && !w.modal_gone {
                w.modal_gone = modal_mask.as_ref().is_some_and(|m| !m.visible(i));
            }
            let content_print = content.get(i).copied().unwrap_or(0);
            if w.modal_gone && !w.gone && let Some(sig) = self.a11y_live_sig(i, content_print) {
                modal_hidden_live.push((element_id(n.id).0, sig));
            }
            let role = if w.gone || w.modal_gone { None } else { self.a11y_role(i) };
            if let Some(role) = role.filter(|_| !self.a11y_repeats_control(i, &slots[w.slot], &mut spoken)) {
                let id = element_id(n.id);
                let live_sig = self.a11y_live_sig(i, content_print);
                let mut print = mix(self.a11y_print(i, role, &w), content_print);
                let parent_slot = &slots[w.slot];
                let parent_role = parent_slot.role;
                let parent_element = parent_slot.element;
                let is_set_item = crate::a11y::roles::ordered_set_item_in(role, parent_role);
                if let Some(list) = self.commit.virtuals.get(&n.path) {
                    if let Some(size) = Self::a11y_virtual_container_set_size(list, role) {
                        print = mix(print, size as u64 + 1);
                    }
                    if crate::a11y::roles::table_container(role)
                        && n.a11y.more.as_ref().and_then(|m| m.row_count).is_none()
                    {
                        print = mix(print, list.keys.len() as u64 + 1);
                    }
                }
                let virtual_pos = is_set_item.then(|| self.a11y_virtual_set_pos(i, parent_role)).flatten();
                if let Some((pos, _, _)) = virtual_pos
                    && n.a11y.more.as_ref().and_then(|m| m.set).is_none()
                {
                    print = mix(print, pos.saturating_sub(1) as u64 + 1);
                }
                if role == Role::Row
                    && crate::a11y::roles::table_container(parent_role)
                    && n.a11y.more.as_ref().and_then(|m| m.row_index).is_none()
                    && let Some(index) = self.a11y_virtual_row_index(i)
                {
                    print = mix(print, index as u64 + 1);
                }
                if let Some(size) = self.a11y_item_set_size(
                    i,
                    is_set_item,
                    parent_role,
                    parent_element,
                    virtual_pos.map(|(_, len, cb)| (len, cb)),
                ) {
                    print = mix(print, size as u64 + 1);
                }
                if n.scroll.is_some() && self.scroll.scrolls.contains_key(&n.id) { scrollers.push((i, w)); }
                if self.a11y_uses_long_field(i) { long_fields.push((i, w, self.a11y_lines_box_print(i, &w))); }
                let explicit_size = n.a11y.more.as_ref().and_then(|m| m.set).map(|(_, size)| size);
                let callback_size = virtual_pos
                    .filter(|&(_, _, from_cb)| from_cb && parent_element == n.parent)
                    .and_then(|(_, size, _)| size);
                if let Some(size) = explicit_size.or(callback_size)
                    && crate::a11y::roles::ordered_set(parent_role)
                {
                    let level = n.a11y.level.unwrap_or(u32::MAX);
                    if slots[w.slot].set_size.is_none_or(|(_, cur)| level <= cur) {
                        slots[w.slot].set_size = Some((size, level));
                    }
                }
                kids.push((w.slot, id));
                if focused == Some(i) {
                    focus = self.link_focus().filter(|&k| n.text.as_ref().is_some_and(|t| k < t.cold.links.len()))
                        .map_or(id, |k| link_id(n.id, k));
                }
                slots.push(Slot { id, element: Some(i), walk: w, role, print, live_sig, set_size: None });
                w.slot = slots.len() - 1;
            }
            walk[i] = w;
        }
        // The root: its title, size, scale and the tooltip showing.
        let tip = self.help_tooltip().map_or(0, |(t, r)| mix(hash_str(t), r.iter().fold(0, |h, v| mix(h, v.to_bits() as u64))));
        let title = self.host.window_title.current().map_or(0, hash_str);
        let said = u64::from(self.host.announcement.said());
        slots[0].print = [self.viewport.0.to_bits() as u64, self.viewport.1.to_bits() as u64, self.env.scale.to_bits() as u64, tip, title, said]
            .into_iter().fold(0, mix);
        // Each node's children and set size are part of what it shows.
        let mut kid_prints = vec![0u64; slots.len()];
        for &(parent, id) in &kids { kid_prints[parent] = mix(kid_prints[parent], id.0); }
        for (k, s) in slots.iter_mut().enumerate() {
            s.print = mix(mix(s.print, kid_prints[k]), s.set_size.map_or(0, |(n, _)| n as u64 + 1));
        }
        Found { slots, kids, focus, scrollers, long_fields, modal_hidden_live }
    }

    /// The nodes of `found` whose `changed` flag is set, built, with their lines and links:
    /// (id, node, fingerprint). `hold_words`: the announcer goes without its words for now.
    fn a11y_build(&self, found: &Found, changed: &[bool], fallback_name: &str, hold_words: bool) -> Vec<(AkId, AkNode, u64)> {
        let mut children: Vec<Vec<AkId>> = vec![Vec::new(); found.slots.len()];
        for &(parent, id) in &found.kids {
            if changed[parent] { children[parent].push(id); }
        }
        let mut out = Vec::with_capacity(changed.iter().filter(|c| **c).count());
        for (k, s) in found.slots.iter().enumerate().filter(|(k, _)| changed[*k]) {
            let Some(i) = s.element else {
                let mut root = AkNode::new(Role::Window);
                root.set_transform(Affine::scale(f64::from(self.env.scale)));
                root.set_bounds(AkRect { x0: 0.0, y0: 0.0, x1: round(self.viewport.0), y1: round(self.viewport.1) });
                let title = self.host.window_title.current().unwrap_or(fallback_name);
                if !title.is_empty() { root.set_label(title); }
                let mut kids = std::mem::take(&mut children[k]);
                // Rune draws `El::help` tooltips itself off macOS: the one showing is the root's child.
                if let Some((tip, r)) = self.help_tooltip() {
                    let mut node = AkNode::new(Role::Tooltip);
                    node.set_label(tip);
                    node.set_bounds(rect(r, [0.0; 2]));
                    kids.push(TOOLTIP);
                    out.push((TOOLTIP, node, s.print));
                }
                // Always there, so its first words are a change a reader announces, not a node
                // that appeared.
                let mut node = AkNode::new(Role::Status);
                let (words, how) = self.host.announcement.words().unwrap_or_default();
                if !words.is_empty() && !hold_words { node.set_label(words); }
                node.set_live(if how == crate::LiveRegion::Assertive { accesskit::Live::Assertive } else { accesskit::Live::Polite });
                node.set_bounds(AkRect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 });
                kids.push(ANNOUNCER);
                out.push((ANNOUNCER, node, s.print));
                if let Some((size, _)) = s.set_size { root.set_size_of_set(size); }
                root.set_children(kids);
                out.push((ROOT, root, s.print));
                continue;
            };
            let mut node = self.a11y_node(i, s.role, &s.walk);
            let n = &self.tree.nodes[i];
            let parent_slot = &found.slots[s.walk.slot];
            let parent_role = parent_slot.role;
            let is_set_item = crate::a11y::roles::ordered_set_item_in(s.role, parent_role);
            if s.role == Role::ListItem
                && parent_role == Role::List
                && parent_slot.element.is_some_and(|p| {
                    self.tree.nodes[p].a11y.more.as_deref().is_some_and(|m| m.list_start.is_some())
                })
            {
                node.set_list_style(accesskit::ListStyle::Numeric);
            }
            if let Some(list) = self.commit.virtuals.get(&n.path) {
                if let Some(size) = Self::a11y_virtual_container_set_size(list, s.role) {
                    node.set_size_of_set(size);
                }
                if crate::a11y::roles::table_container(s.role) && node.row_count().is_none() {
                    node.set_row_count(list.keys.len());
                }
            }
            // An app's own place in the set or table wins over the virtual list's index.
            let virtual_pos = is_set_item.then(|| self.a11y_virtual_set_pos(i, parent_role)).flatten();
            if let Some((pos, _, _)) = virtual_pos && node.position_in_set().is_none() {
                node.set_position_in_set(pos.saturating_sub(1));
            }
            if s.role == Role::Row
                && node.row_index().is_none()
                && crate::a11y::roles::table_container(parent_role)
                && let Some(index) = self.a11y_virtual_row_index(i)
            {
                node.set_row_index(index);
            }
            // Set items carry their own size_of_set when levelled (flat trees/treegrids) or when
            // their container is not an ordered set (e.g. articles in a virtual log or region).
            if let Some(size) = self.a11y_item_set_size(
                i,
                is_set_item,
                parent_role,
                parent_slot.element,
                virtual_pos.map(|(_, len, cb)| (len, cb)),
            ) {
                node.set_size_of_set(size);
            }
            if let Some((size, _)) = s.set_size { node.set_size_of_set(size); }
            // Its text's lines and links come first, then its element children.
            let mut text = vec![(s.id, node)];
            self.a11y_text_nodes(i, &s.walk, &mut text);
            let mut text = text.into_iter();
            let (id, mut node) = text.next().unwrap_or((s.id, AkNode::new(s.role)));
            let mut kids = node.children().to_vec();
            kids.append(&mut children[k]);
            node.set_children(kids);
            out.push((id, node, s.print));
            out.extend(text.map(|(id, n)| (id, n, s.print)));
        }
        out
    }

    /// Row `i`'s 0-based index in the virtual list it is a direct row of (for table `row_index`).
    fn a11y_virtual_row_index(&self, i: usize) -> Option<usize> {
        let n = &self.tree.nodes[i];
        let list = self.commit.virtuals.get(&self.tree.nodes[n.parent?].path)?;
        list.index_of(n.key.as_deref()?)
    }

    /// Container-level fallback `size_of_set` for a virtual list: suppressed when
    /// `El::virtual_row_set_pos` is set so unknown totals do not leak the loaded row count.
    fn a11y_virtual_container_set_size(
        list: &crate::el::virtual_list::VirtualList,
        role: Role,
    ) -> Option<usize> {
        if !crate::a11y::roles::ordered_set(role) || list.set_pos.is_some() {
            return None;
        }
        Some(list.eager_set_items.as_ref().map_or(list.keys.len(), |e| e.total(true)))
    }

    /// Resolved 1-based `(position, optional_size, from_callback)` for direct virtual row `i`,
    /// or `None` when not in a virtual list or marked non-item by `El::virtual_row_set_pos` /
    /// eager `El::virtualize` role filtering.
    pub(crate) fn a11y_virtual_set_pos(
        &self,
        i: usize,
        parent_role: Role,
    ) -> Option<(usize, Option<usize>, bool)> {
        let n = &self.tree.nodes[i];
        let list = self.commit.virtuals.get(&self.tree.nodes[n.parent?].path)?;
        let index = list.index_of(n.key.as_deref()?)?;
        if let Some(f) = &list.set_pos {
            let (pos, size) = f.get(index)?;
            return Some((pos, size, true));
        }
        if let Some(eager) = &list.eager_set_items {
            let (ord, total) = eager.pos_of(index, crate::a11y::roles::ordered_set(parent_role))?;
            return Some((ord + 1, Some(total), false));
        }
        Some((index + 1, Some(list.keys.len()), false))
    }

    /// Per-item `size_of_set` for an ordered-set item: levelled items carry their level's explicit
    /// or callback-supplied size, and items whose container does not own the set size (such as
    /// `article` rows in a `log`, `region`, or omitted virtual wrapper) carry their explicit or
    /// virtual list count.
    fn a11y_item_set_size(
        &self,
        i: usize,
        is_set_item: bool,
        parent_role: Role,
        parent_element: Option<usize>,
        virtual_size: Option<(Option<usize>, bool)>,
    ) -> Option<usize> {
        if !is_set_item {
            return None;
        }
        let n = &self.tree.nodes[i];
        let explicit = n.a11y.more.as_ref().and_then(|m| m.set).map(|(_, size)| size);
        let (virtual_len, from_callback) = virtual_size.unwrap_or((None, false));
        if n.a11y.level.is_some() {
            return explicit.or_else(|| from_callback.then_some(virtual_len).flatten());
        }
        if crate::a11y::roles::ordered_set(parent_role) {
            return if explicit.is_some() || parent_element == n.parent { None } else { virtual_len };
        }
        explicit.or(virtual_len)
    }
}
