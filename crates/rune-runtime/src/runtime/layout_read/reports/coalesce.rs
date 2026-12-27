//! Linear-time observer action coalescing and cached scrollport rect resolution for [`super`].
//!
//! Observer passes (`report_rects`, `report_drawn_active`, `report_visible_active`) previously
//! called `ActionQueue::retain` before every pushed action, turning a pass with `K` changed
//! observers into `O(K^2)` scans. [`ObserverBatch`] defers deduplication until the pass ends:
//! when no prior matching action is queued and live node paths are unique, newly pushed actions
//! stay in place with zero `retain` scans; otherwise a single reverse pass keeps only the latest
//! entry per `(variant, NodePath)` using a SipHash [`std::collections::HashSet`].
//!
//! [`cached_laid_out_tree`] mirrors `RuntimeCore::laid_out_tree` bit-for-bit on the exact-tree,
//! `meta_ready` scroll fast path when no `above`, `sticky`, `virtual_list`, or non-scroll entry
//! is active, reusing `LayoutGate::scrollports` in exact child-to-root `f64` order.

use super::*;

/// Observer action family emitted by a single reporting pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ObserverScope {
    Layout,
    ScreenLayout,
    DrawnLayout,
    Visible,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ObserverTag {
    Layout,
    ScreenLayout,
    DrawnLayout,
    Visible,
    Intersection,
}

impl ObserverScope {
    #[inline]
    fn key(self, action: &Action) -> Option<(ObserverTag, &types::NodePath)> {
        match (self, action) {
            (Self::Layout, Action::Layout(p, _)) => Some((ObserverTag::Layout, p)),
            (Self::ScreenLayout, Action::ScreenLayout(p, _)) => {
                Some((ObserverTag::ScreenLayout, p))
            }
            (Self::DrawnLayout, Action::DrawnLayout(p, ..)) => Some((ObserverTag::DrawnLayout, p)),
            (Self::Visible, Action::Visible(p, _)) => Some((ObserverTag::Visible, p)),
            (Self::Visible, Action::Intersection(p, _)) => Some((ObserverTag::Intersection, p)),
            _ => None,
        }
    }

    #[inline]
    fn matches(self, action: &Action) -> bool {
        self.key(action).is_some()
    }
}

/// Captures the queue watermark before an observer reporting pass and compacts superseded entries
/// once the pass finishes, preserving exact `retain` + `push` latest-wins semantics.
#[must_use]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct ObserverBatch {
    scope: ObserverScope,
    prior_len: usize,
    unique_paths: bool,
}

impl ObserverBatch {
    /// Starts a coalescing batch at `queue.len()`.
    ///
    /// Pass `unique_paths = true` only when the pass cannot emit two matching actions with the
    /// same `(variant, NodePath)` (for example, when `tree.node_index.is_synced_len(live_len)`
    /// holds across distinct observer indices).
    #[inline]
    #[doc(hidden)]
    pub fn begin(queue: &ActionQueue, unique_paths: bool, scope: ObserverScope) -> Self {
        Self { scope, prior_len: queue.len(), unique_paths }
    }

    /// Compacts earlier matching actions superseded by entries pushed since [`Self::begin`].
    ///
    /// Pre-existing actions whose `(variant, NodePath)` was not emitted during this pass, and
    /// unrelated actions interleaved between earlier and newer observer actions, stay untouched in
    /// their original relative order.
    #[inline]
    #[doc(hidden)]
    pub fn finish(self, queue: &mut ActionQueue) {
        let total = queue.len();
        let new_count = total.saturating_sub(self.prior_len);
        if new_count == 0 {
            return;
        }
        let has_prior = self.prior_len > 0
            && queue
                .iter()
                .take(self.prior_len)
                .any(|a| self.scope.matches(a));
        if !has_prior && (self.unique_paths || new_count == 1) {
            return;
        }
        self.compact_cold(queue, total, new_count, has_prior);
    }

    #[cold]
    #[inline(never)]
    fn compact_cold(
        self,
        queue: &mut ActionQueue,
        total: usize,
        new_count: usize,
        has_prior: bool,
    ) {
        if has_prior && new_count == 1 {
            let Some((tag, path)) = queue.iter().next_back().and_then(|a| self.scope.key(a)) else {
                return;
            };
            let path = path.clone();
            let mut idx = 0usize;
            queue.retain(|a| {
                let cur = idx;
                idx += 1;
                cur == self.prior_len
                    || self.scope.key(a).is_none_or(|(t, p)| t != tag || *p != path)
            });
            return;
        }
        let (keep, any_dropped) =
            compute_keep_mask(queue, total, self.prior_len, new_count, has_prior, self.scope);
        if !any_dropped {
            return;
        }
        let mut idx = 0usize;
        queue.retain(|_| {
            let keep_it = keep[idx];
            idx += 1;
            keep_it
        });
    }
}

fn compute_keep_mask(
    queue: &ActionQueue,
    total: usize,
    prior_len: usize,
    new_count: usize,
    has_prior: bool,
    scope: ObserverScope,
) -> (Vec<bool>, bool) {
    let mut seen: std::collections::HashSet<(ObserverTag, &str)> =
        std::collections::HashSet::with_capacity(new_count);
    let mut keep = vec![true; total];
    let mut any_dropped = false;
    let scan_len = if has_prior { total } else { new_count };
    for (rev_offset, action) in queue.iter().rev().take(scan_len).enumerate() {
        let idx = total - 1 - rev_offset;
        let Some((tag, path)) = scope.key(action) else {
            continue;
        };
        let duplicate = if idx >= prior_len {
            !seen.insert((tag, path.as_str()))
        } else {
            seen.contains(&(tag, path.as_str()))
        };
        if duplicate {
            keep[idx] = false;
            any_dropped = true;
        }
    }
    (keep, any_dropped)
}

#[inline]
pub(super) fn scroll_offset_bits(scrolls: &HashMap<NodeId, ScrollState>, id: NodeId) -> (u64, u64) {
    scrolls
        .get(&id)
        .map_or((0, 0), |st| (st.offset.to_bits(), st.x.shift().to_bits()))
}

#[inline]
pub(super) fn exact_all_scrolls_match(
    scrolls: &HashMap<NodeId, ScrollState>,
    prev: &[(NodeId, (u64, u64))],
) -> bool {
    scrolls.len() == prev.len()
        && prev.iter().all(|&(id, bits)| {
            scrolls
                .get(&id)
                .is_some_and(|st| (st.offset.to_bits(), st.x.shift().to_bits()) == bits)
        })
}

pub(super) fn capture_all_scrolls(
    scrolls: &HashMap<NodeId, ScrollState>,
    out: &mut Vec<(NodeId, (u64, u64))>,
) {
    out.clear();
    out.extend(
        scrolls
            .iter()
            .map(|(&id, st)| (id, (st.offset.to_bits(), st.x.shift().to_bits()))),
    );
}

/// Resolves node `i`'s scrolled layout rect `[x, y, w, h]` directly from `LayoutGate::scrollports`
/// in the exact child-to-root `f64` subtraction order of `tracks::scrolled_delta_f64_tree`,
/// matching `RuntimeCore::laid_out_tree(i)` bit-for-bit when `i` has no `above` ancestor,
/// `tree.has_sticky` is false, `commit.virtuals` is empty, and every cached scrollport belongs to
/// a node with `scroll.is_some()`.
#[inline]
#[doc(hidden)]
pub fn cached_laid_out_tree(
    geom: types::NodeGeom<'_>,
    node: &Node,
    i: usize,
    span: &[u32],
    scrollports: &[(NodeId, (u64, u64))],
) -> [f32; 4] {
    let t = geom.target_of(node, geom.origin(i));
    let (mut sx, mut sy) = (0.0_f64, 0.0_f64);
    for &sp in span {
        // `scroll_offset_bits` stores `(offset.to_bits(), x.shift().to_bits())` (Y first, X second).
        let (y_bits, x_bits) = scrollports[sp as usize].1;
        sx -= f64::from_bits(x_bits);
        sy -= f64::from_bits(y_bits);
    }
    let (w, h) = geom.size(node);
    [(f64::from(t[0]) + sx) as f32, (f64::from(t[1]) + sy) as f32, w, h]
}

impl RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn eval_layout_observer(
        &mut self,
        i: usize,
        screen: bool,
        quiet: bool,
        ox: f32,
        oy: f32,
        k: f32,
        scale: u32,
        old: Option<([f32; 4], u32)>,
        laid: Option<[f32; 4]>,
        queued: &mut bool,
    ) -> Option<([f32; 4], u32)> {
        if self.subtree_exiting(i) || (!screen && self.tree.node(i).handlers.on_layout.is_none()) {
            return None;
        }
        let [x, y, w, h] = laid.unwrap_or_else(|| self.laid_out_tree(i));
        let r = [x * k + ox, y * k + oy, w * k, h * k];
        let scale_changed = !screen && old.is_some_and(|(_, s)| s != scale);
        let rect_changed = if !screen && self.tree.node(i).handlers.on_layout_exact {
            old.is_none_or(|(prev, _)| {
                prev.into_iter().zip(r).any(|(a, b)| (a - b).abs() > 0.0)
            })
        } else {
            moved(old.map(|(r, _)| r), Some(r))
        };
        if !quiet && (rect_changed || scale_changed) {
            let path = self.tree.node(i).path.clone();
            *queued = true;
            // Coalescing across the queue runs once at the end of `report_rects` via `ObserverBatch`.
            self.frame.queue.push(if screen {
                Action::ScreenLayout(path, r)
            } else {
                Action::Layout(path, r)
            });
        } else if let Some(old) = old.filter(|_| !quiet) {
            // Unchanged: keep the rect last reported, so drift below the threshold adds up.
            return Some(old);
        }
        Some((r, scale))
    }
}
