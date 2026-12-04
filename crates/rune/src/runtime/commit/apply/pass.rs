//! The per-commit node walk: `apply` hands it this commit's nodes and the decisions its phases
//! made, and takes back the scratch buffers it returns to the reusable store.
use super::*;

/// One commit's node walk.
pub(super) struct ApplyPass<'a> {
    pub(super) rt: &'a mut RuntimeCore,
    pub(super) tx: &'a Tx,
    pub(super) landing: Landing,
    pub(super) nodes: &'a mut [Node],
    pub(super) now: f64,
    pub(super) time_scaled: bool,
    /// Per node: neither it nor anything under it drew in the last build, and this layout keeps
    /// it out of sight.
    pub(super) unseen: Vec<bool>,
    /// The `unseen` nodes a virtual list may re-enter.
    pub(super) unseen_ids: HashSet<NodeId>,
    /// Memo spans whose per-node diff is a guaranteed no-op.
    pub(super) skip_spans: &'a [memo_reuse::CleanApplySpan],
    /// Live rows this commit's growth stacks report, by node id.
    pub(super) live_by_id: HashMap<NodeId, row_reorder::LiveRow>,
    /// Nodes whose exits ride their parent's: an inked live row carries its contents' exits.
    pub(super) exit_parents: HashSet<NodeId>,
    /// Flights this commit lands instead of re-aiming.
    pub(super) flight_landings: Vec<NodeId>,
    pub(super) rides_y: Vec<bool>,
    pub(super) parent_dh: Vec<f32>,
    /// Per node: held at its landing width this commit (`El::hold_landing_width`).
    pub(super) held: Vec<bool>,
    /// `landing_holds`' answers: (node index, inset its contents start from).
    pub(super) holds: Vec<(usize, f32)>,
    /// This commit may leave nodes that read the same as the last build entirely alone.
    pub(super) can_skip_apply: bool,
    /// Per node: a reused unkeyed absolute sibling whose frame must snap this commit.
    pub(super) unkeyed_snap: Vec<bool>,
    /// `El::matched` elements of this tree: (id, index, newly mounted).
    pub(super) arrivals: Vec<(Rc<str>, usize, bool)>,
    pub(super) mounted: Vec<bool>,
    /// Nodes this commit slid from where they were drawn, or under an ancestor that slid.
    pub(super) slid: Vec<bool>,
    /// How far the top of each node's contents moved down in its growth row (drawn less new).
    pub(super) top_moved: Vec<f32>,
    pub(super) has_virtuals: bool,
    pub(super) fit_ride: f32,
    pub(super) anchor_unchanged: bool,
    pub(super) keeps_flights: bool,
    pub(super) landed: bool,
    /// The live row the walk is inside, and the index of its root. A crossing carries its paint
    /// and exits; a resizing row carries its inset. Its stationary neighbour only rounds a
    /// changed corner, not its opacity or contents.
    pub(super) live_row: Option<(usize, row_reorder::LiveRow)>,
}

/// What the walk hands back: the buffers `apply` returns to its reusable scratch.
pub(super) struct PassOutput {
    pub(super) landed: bool,
    pub(super) arrivals: Vec<(Rc<str>, usize, bool)>,
    pub(super) mounted: Vec<bool>,
    pub(super) slid: Vec<bool>,
    pub(super) top_moved: Vec<f32>,
    pub(super) rides_y: Vec<bool>,
    pub(super) parent_dh: Vec<f32>,
    pub(super) held: Vec<bool>,
    pub(super) unseen: Vec<bool>,
    pub(super) unkeyed_snap: Vec<bool>,
    pub(super) exit_parents: HashSet<NodeId>,
}

impl ApplyPass<'_> {
    /// Walks this commit's nodes in order, skipping the memo spans that need no per-node work.
    pub(super) fn drive_nodes(&mut self) {
        let skip_spans = self.skip_spans;
        let mut last = paint_tracks::Finder::default();
        let mut skip_cursor = 0usize;
        let mut at = 0usize;
        while at < self.nodes.len() {
            while skip_cursor < skip_spans.len() && skip_spans[skip_cursor].new_start + skip_spans[skip_cursor].len <= at {
                skip_cursor += 1;
            }
            if let Some(span) = skip_spans.get(skip_cursor).filter(|s| s.new_start == at).copied() {
                // A memo span reused where it stood keeps the paint tracks it had.
                for k in 0..span.len {
                    self.nodes[span.new_start + k].scale_track = self.rt.tree.nodes[span.old_start + k].scale_track;
                }
                last.advance(span.old_start + span.len);
                at += span.len;
                continue;
            }
            at += 1;
            self.apply_node(at - 1, &mut last);
        }
    }

    /// Returns the walk's buffers, ending its borrows of the runtime and its nodes.
    pub(super) fn into_parts(self) -> PassOutput {
        PassOutput {
            landed: self.landed,
            arrivals: self.arrivals,
            mounted: self.mounted,
            slid: self.slid,
            top_moved: self.top_moved,
            rides_y: self.rides_y,
            parent_dh: self.parent_dh,
            held: self.held,
            unseen: self.unseen,
            unkeyed_snap: self.unkeyed_snap,
            exit_parents: self.exit_parents,
        }
    }
}
