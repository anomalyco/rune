//! `Tx::scroll_into_view` and `Tx::scroll_center`: revealing or centring a keyed element,
//! virtual row or `TextHighlight` inside its scroll viewport.
use super::*;
use crate::el::virtual_list::VirtualList;

/// One `Tx::scroll_into_view`, `Tx::scroll_center` or `Tx::scroll_center_highlight_*` request.
#[derive(Clone, Debug)]
pub(crate) struct ScrollReveal {
    pub scope: Option<String>,
    pub key: String,
    /// Optional `TextHighlight` key resolved anywhere inside `key`'s subtree.
    pub highlight: Option<String>,
    /// Centre the target vertically rather than scroll it just into view.
    pub center: bool,
    /// Skip vertical scrolling when the target is already fully visible inside the viewport.
    pub unless_visible: bool,
    /// Glide there on the scroll spring rather than jump.
    pub animated: bool,
}

impl ScrollReveal {
    pub fn into_view(scope: Option<String>, key: String) -> Self {
        ScrollReveal { scope, key, highlight: None, center: false, unless_visible: false, animated: false }
    }

    pub fn center(scope: Option<String>, key: String, animated: bool) -> Self {
        ScrollReveal { scope, key, highlight: None, center: true, unless_visible: false, animated }
    }

    pub fn center_unless_visible(scope: Option<String>, key: String, animated: bool) -> Self {
        ScrollReveal { scope, key, highlight: None, center: true, unless_visible: true, animated }
    }

    pub fn center_highlight(scope: Option<String>, row: String, highlight: String, animated: bool) -> Self {
        ScrollReveal { scope, key: row, highlight: Some(highlight), center: true, unless_visible: false, animated }
    }

    pub fn center_highlight_unless_visible(scope: Option<String>, row: String, highlight: String, animated: bool) -> Self {
        ScrollReveal { scope, key: row, highlight: Some(highlight), center: true, unless_visible: true, animated }
    }
}

/// Whether virtual list `list_path` matches a scope prefix `scope` from a key path: exact
/// path, `/`-aligned encoded path suffix, or keyed-ancestor suffix (skipping unkeyed `#n`
/// segments and decoding escaped keys).
fn list_matches_scope(list_path: &str, scope: &str) -> bool {
    if scope.is_empty() {
        return false;
    }
    list_path == scope
        || list_path.strip_suffix(scope).is_some_and(|head| head.ends_with('/'))
        || element_path::keyed_suffix_matches(list_path, scope)
}

/// Resolves one candidate row key against `list`, accepting either the raw row key or its
/// escaped path segment (`#!...`).
fn row_index(list: &VirtualList, candidate: &str) -> Option<usize> {
    list.index_of(candidate).or_else(|| {
        candidate
            .starts_with("#!")
            .then(|| element_path::decode_key_segment(candidate))
            .flatten()
            .and_then(|decoded| list.index_of(&decoded))
    })
}

/// Resolves a scroll selector `key` (within optional ancestor `scope`) against unmounted
/// virtual `lists` (`(list_path, list)` in tree order), returning `(list_index, row_index)`.
///
/// Direct row matches (plain key or `scope/row`) take precedence over descendant-path matches
/// (`scope/row/mark`, then `row/mark`) so a scoped row in a later list beats an earlier list
/// whose row key happens to equal that scope name.
pub(super) fn resolve_virtual_row_in(
    lists: &[(&str, &VirtualList)],
    scope: Option<&str>,
    key: &str,
) -> Option<(usize, usize)> {
    if key.is_empty() {
        return None;
    }
    let allowed = |&(path, list): &(&str, &VirtualList)| {
        in_scope(path, scope) && in_scope(&list.scroll_path, scope)
    };

    // Pass 1: plain row key (`"row"`, including row keys containing `/`) or scoped row path
    // (`"scope/row"`, including multi-segment scopes, full paths and escaped segments).
    for (list_idx, entry @ &(path, list)) in lists.iter().enumerate() {
        if !allowed(entry) {
            continue;
        }
        if let Some(row_idx) = list.index_of(key) {
            return Some((list_idx, row_idx));
        }
        if let Some(row_idx) = key.rmatch_indices('/').find_map(|(at, _)| {
            let (prefix, row_key) = (&key[..at], &key[at + 1..]);
            list_matches_scope(path, prefix).then(|| row_index(list, row_key))?
        }) {
            return Some((list_idx, row_idx));
        }
    }

    // Pass 2: scoped descendant path (`"scope/row/mark"`, for an element or `TextHighlight`
    // inside `row`). Longest row key wins when row keys contain `/`.
    for (list_idx, entry @ &(path, list)) in lists.iter().enumerate() {
        if !allowed(entry) {
            continue;
        }
        if let Some(row_idx) = key.rmatch_indices('/').find_map(|(at, _)| {
            let (prefix, after) = (&key[..at], &key[at + 1..]);
            if !list_matches_scope(path, prefix) {
                return None;
            }
            after.rmatch_indices('/').find_map(|(end, _)| row_index(list, &after[..end]))
        }) {
            return Some((list_idx, row_idx));
        }
    }

    // Pass 3: unscoped descendant path (`"row/mark"`). Longest row key wins when row keys
    // contain `/`.
    for (list_idx, entry @ &(_, list)) in lists.iter().enumerate() {
        if !allowed(entry) {
            continue;
        }
        if let Some(row_idx) = key.rmatch_indices('/').find_map(|(at, _)| row_index(list, &key[..at])) {
            return Some((list_idx, row_idx));
        }
    }

    None
}

/// The offset that centres `[top, top + height)` in the viewport, or that scrolls it into view
/// from `offset`, before clamping.
pub(in crate::runtime) fn place(center: bool, offset: f64, top: f64, height: f64, viewport: f64, margin: f64) -> f64 {
    if center {
        (top - ((viewport - height) * 0.5).max(0.0)).max(0.0)
    } else {
        scroll_edge::reveal(offset, top, height, viewport, margin)
    }
}

impl RuntimeCore {
    /// Intersects a vertical screen span `[start, end]` (in view points) with the host's
    /// unobstructed visual viewport (`visual_viewport_y`, else `0..viewport.1 - keyboard_inset`
    /// converted to view points). Returns `(start, end)` unchanged when no inset is active, any
    /// bound is non-finite, or the intersection is empty (for example when the soft keyboard
    /// covers the entire viewport).
    pub(in crate::runtime) fn clip_visible_y(&self, start: f64, end: f64) -> (f64, f64) {
        if !start.is_finite() || !end.is_finite() {
            return (start, end);
        }
        let zoom = f64::from(self.host.zoom().max(1e-3));
        let band = self.host.visual_viewport_y
            .map(|(top, bottom)| (f64::from(top) / zoom, f64::from(bottom) / zoom))
            .or_else(|| {
                let kb = f64::from(self.host.keyboard_inset());
                (kb > 0.0).then(|| (0.0, (f64::from(self.viewport.1) - kb / zoom).max(0.0)))
            });
        let Some((vis_top, vis_bottom)) = band else { return (start, end) };
        if !vis_top.is_finite() || !vis_bottom.is_finite() {
            return (start, end);
        }
        let clipped_start = start.max(vis_top);
        let clipped_end = end.min(vis_bottom);
        if clipped_end > clipped_start {
            (clipped_start, clipped_end)
        } else {
            (start, end)
        }
    }

    /// Returns `(top_inset, visible_height)` in view points for a scroll viewport spanning
    /// `[start, start + height)` after intersecting with [`Self::clip_visible_y`]. Returns
    /// `(0.0, height)` untouched when no clipping applies, any input is non-finite/non-positive,
    /// or the intersection is empty.
    pub(in crate::runtime) fn visible_viewport_band(&self, start: f64, height: f64) -> (f64, f64) {
        if !start.is_finite() || !height.is_finite() || height <= 0.0 {
            return (0.0, height);
        }
        let end = start + height;
        let (vis_start, vis_end) = self.clip_visible_y(start, end);
        if vis_start == start && vis_end == end {
            (0.0, height)
        } else {
            (vis_start - start, vis_end - vis_start)
        }
    }

    /// Scrolls so row or highlight `r.key` shows, or sits centred when `r.center`. A virtual row
    /// placed by estimates may measure differently once mounted, along with the rows around it,
    /// so this places it again from what the commit measured until it stays put. Those commits
    /// are `instant` when the request's was, or when it glides: the glide then starts back
    /// where the viewport stood and runs to that place, keeping the speed of one already running.
    pub(in crate::runtime) fn reveal_row(&mut self, app: &mut dyn AppDriver, r: &ScrollReveal, instant: bool, released: &[NodeId]) {
        let (scope, key, highlight) = (r.scope.as_deref(), r.key.as_str(), r.highlight.as_deref());
        self.resolve_stale_virtuals_for_reveal(app, scope, key);
        let glide = r.animated && !instant && !self.reduced_motion && !self.settled;
        let (mut window, was) = self.reveal_row_once(app, r, true, instant || glide, released);
        for _ in 0..8 {
            if !window { break; }
            window = self.reveal_row_once(app, r, false, instant || glide, released).0;
        }
        if glide && let Some(Was { id, offset: start, glide: v, viewport }) = was
            && let Some(st) = self.scroll.scrolls.get_mut(&id)
            && (st.offset - start).abs() > 0.5
        {
            // A long trip cuts to a couple of viewports out first, as `Tx::scroll_to` does.
            let end = st.offset;
            let reach = scroll_bottom::GLIDE_REACH * viewport;
            let before = st.offset;
            st.offset = start.clamp(end - reach, end + reach);
            let aim = if released.contains(&id) { GlideTo::OffsetDetached(end) } else { GlideTo::Offset(end) };
            st.mode = st.mode.to_glide(scroll_offset::retarget_v(crate::tok::motion::GLIDE, st.offset, v.unwrap_or(0.0), end), aim);
            st.spring = None;
            st.moved();
            if (st.offset - before).abs() > 1e-6 { st.note_source(crate::ScrollSource::Programmatic); }
            if self.virtual_window_changed() {
                self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
            }
        }
        self.reveal_row_x(app, scope, key, highlight, instant || glide);
    }

    /// One placement of [`Self::reveal_row`]: whether it committed, and on the first, where the
    /// viewport stood before. After the first, it moves only when the row would land somewhere
    /// else.
    fn reveal_row_once(&mut self, app: &mut dyn AppDriver, r: &ScrollReveal, first: bool, instant: bool, released: &[NodeId]) -> (bool, Option<Was>) {
        let (scope, key, highlight, center) = (r.scope.as_deref(), r.key.as_str(), r.highlight.as_deref(), r.center);
        let target_node = self.resolve_reveal_target(scope, key, highlight)
            .map(|(i, [_, y0, _, y1], is_whole_node)| (i, y0, (y1 - y0).max(0.0), is_whole_node));
        let mut estimated = false;
        let geometry = target_node.and_then(|(i, target_top, target_h, is_whole_node)| {
            let s = self.viewport_of(i).filter(|&s| in_scope(&self.tree.nodes[s].path, scope))?;
            let parent = &self.tree.nodes[s];
            let (laid_top, laid_h) = (target_top - parent.target[1], target_h);
            let (top, height) = std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent())
                .take_while(|&p| p != s)
                .find_map(|row| {
                    let c = self.tree.nodes[row].parent()?;
                    self.tree.nodes[c].growth.as_ref()?;
                    let stack = self.motion.stacks.get(&self.tree.nodes[c].id)?;
                    let rid = self.tree.nodes[row].id;
                    let mut count = 0usize;
                    let before_r: f32 = stack.order.iter()
                        .take_while(|&&id| id != rid)
                        .filter_map(|id| self.motion.grows.get(id))
                        .map(|g| { count += 1; g.h })
                        .sum::<f32>() + stack.gap * count as f32;
                    let r_top = (self.tree.nodes[c].target[1] - parent.target[1]) + stack.pad_top + before_r;
                    let r_h = self.motion.grows.get(&rid).map_or(self.tree.nodes[row].local.h, |g| g.h);
                    if i == row && is_whole_node {
                        Some((r_top, r_h))
                    } else {
                        let in_row = target_top - self.tree.nodes[row].target[1];
                        Some((r_top + in_row, target_h))
                    }
                })
                .unwrap_or((laid_top, laid_h));
            let origin = self.virtual_layout_origin_between(i, s);
            let laid_end = self.scroll_children(s)
                .map(|c| f64::from(self.tree.nodes[c].target[3] - parent.target[1]) + self.virtual_omitted_under(c, &parent.path))
                .reduce(f64::max)
                .unwrap_or(0.0);
            Some((parent.path.to_string(), f64::from(top) + origin, f64::from(height), f64::from(parent.local.h), f64::from(laid_top) + origin, f64::from(laid_h), laid_end))
        }).or_else(|| {
            let (v, index) = self.resolve_virtual_row(scope, key)?;
            if v.horizontal { return None; }
            estimated = true;
            let top = f64::from(v.top) + f64::from(v.pad_top) + v.item_offset(index);
            let height = v.item_extent_f64(index);
            let end = f64::from(v.top) + f64::from(v.pad_top) + v.prefix(v.row_count()) + f64::from(v.pad_bottom);
            Some((v.scroll_path.clone(), top, height, f64::from(v.viewport), top, height, end))
        });
        let Some((path, top, height, viewport, laid_top, laid_h, laid_end)) = geometry else { return (false, None) };
        // Stuck headers cover the viewport's top: land the row below them.
        let Some(cover) = self.stuck_cover_for(&path, scope, key, highlight) else { return (false, None) };
        let margin = self.node(&path).map_or(0.0, |n| f64::from(n.scroll_edges.margin));
        let Some(&id) = self.tree.path_ids.get(path.as_str()) else { return (false, None) };
        let Some(&s_idx) = self.tree.node_index.get(&id) else { return (false, None) };
        if self.tree.nodes[s_idx].hidden { return (false, None); }
        // Intersect the scroll viewport's vertical span with `visual_viewport_y` / `keyboard_inset`
        // so soft keyboards and shifted visual viewports do not obscure revealed targets.
        let [_, sy] = scrolled_delta_f64(&self.tree.nodes, &self.scroll.scrolls, &self.commit.virtuals, s_idx);
        let vp_start = f64::from(self.tree.nodes[s_idx].target[1]) + sy;
        let (top_inset, vis_viewport) = self.visible_viewport_band(vp_start, viewport);
        let vis_cover = (cover - top_inset).max(0.0);
        let top_shift = top_inset + vis_cover;
        let (top, height) = (top - top_shift, height + vis_cover);
        let (laid_top, laid_h) = (laid_top - top_shift, laid_h + vis_cover);
        let stick = self.tree.nodes[s_idx].scroll.is_some_and(|s| s.stick_bottom);
        let detach = stick && released.contains(&id);
        let max = self.scroll_overflow(s_idx).max(0.0);
        let (was, cur, pinned) = {
            let Some(scroll) = self.scroll.scrolls.get_mut(&id) else { return (false, None) };
            let was = first.then_some(Was { id, offset: scroll.offset, glide: scroll.glide(), viewport });
            scroll.max = max;
            if first {
                if detach { scroll.release_pin(); } else { scroll.halt(); }
            }
            // Only test visibility on the initial mounted placement so an unmounted row temporarily
            // brought into view on pass 0 is still centred on its measured highlight in pass 1.
            if r.unless_visible && first && !estimated {
                let reveal_to = scroll_edge::reveal(scroll.offset, top, height, vis_viewport, margin).clamp(0.0, scroll.max);
                if (reveal_to - scroll.offset).abs() <= 0.5 {
                    if detach { scroll.release_pin(); }
                    self.scroll.requests.step(requests::Event::Stop { viewport: &path });
                    return (false, was);
                }
            }
            if first && !detach { scroll.let_down = false; }
            (was, scroll.offset, scroll.pinned())
        };
        let raw_offset = place(center, cur, top, height, vis_viewport, margin).clamp(0.0, max);
        let offset = if estimated {
            if let Some(scroll) = self.scroll.scrolls.get_mut(&id) {
                scroll.snap.clear_axis(false);
            }
            raw_offset
        } else if !first || (raw_offset - cur).abs() > 1e-6 {
            let eff_margin = margin.min(((vis_viewport - height) / 2.0).max(0.0));
            let vis_lo = top + height + eff_margin - vis_viewport;
            let vis_hi = top - eff_margin;
            self.snap_reveal_target(s_idx, false, raw_offset, (vis_lo, vis_hi), max)
        } else {
            cur
        };
        let laid_max = (laid_end - viewport).max(0.0);
        let laid_to = place(center, cur, laid_top, laid_h, vis_viewport, margin).clamp(0.0, laid_max);
        let at_end = !detach && stick && (pinned || offset >= max - 0.5) && laid_to >= laid_max - 0.5;
        let effects = self.scroll.requests.step(requests::Event::Place { first, scope, key, highlight,
            viewport: &path, center, detach, at_end, from: cur, to: offset });
        let Some(effect) = effects.into_iter().next() else { return (false, was) };
        let Some(scroll) = self.scroll.scrolls.get_mut(&id) else { return (false, was) };
        match effect {
            requests::Effect::Move(to) => {
                let before = scroll.offset;
                scroll.offset = to;
                scroll.mode = scroll.mode.to_rest();
                if detach && scroll.offset >= scroll.max - 0.5 { scroll.let_down = true; }
                scroll.moved();
                if (scroll.offset - before).abs() > 1e-6 { scroll.note_source(crate::ScrollSource::Programmatic); }
            }
            requests::Effect::Rest => {
                scroll.mode = scroll.mode.to_rest();
                if detach && scroll.offset >= scroll.max - 0.5 { scroll.let_down = true; }
                return (false, was);
            }
        }
        let window = if first || estimated { self.virtual_window_changed() } else { self.virtual_viewport_uncovered() };
        if window {
            self.commit_virtual_scroll(app, &Tx { commit: if instant { Commit::Instant } else { Commit::Animate }, ..Tx::default() });
            // The commit measured rows that were estimates: the next placement clamps to the end
            // they make.
            if let Some(i) = self.tree.nodes.iter().position(|n| n.id == id) {
                let max = self.scroll_overflow(i).max(0.0);
                if let Some(scroll) = self.scroll.scrolls.get_mut(&id) {
                    scroll.max = max;
                    scroll.mode = scroll.mode.to_rest();
                    if detach && scroll.offset >= scroll.max - 0.5 { scroll.let_down = true; }
                }
            }
        }
        (window, was)
    }
}

impl RuntimeCore {
    /// Resolves a scroll selector `key` (within optional ancestor `scope`) to an unmounted
    /// virtual list and row index in tree order.
    pub(super) fn resolve_virtual_row(&self, scope: Option<&str>, key: &str) -> Option<(&VirtualList, usize)> {
        if key.is_empty() || self.commit.virtuals.is_empty() {
            return None;
        }
        let lists: Vec<(&str, &VirtualList)> = self.tree.nodes.iter()
            .filter_map(|n| Some((n.path.as_str(), self.commit.virtuals.get(n.path.as_str())?)))
            .collect();
        let (list_idx, row_idx) = resolve_virtual_row_in(&lists, scope, key)?;
        Some((lists[list_idx].1, row_idx))
    }
}

/// Where a reveal's viewport stood before it moved, for the glide that follows.
struct Was {
    id: NodeId,
    offset: f64,
    glide: Option<f32>,
    viewport: f64,
}

#[cfg(test)]
#[path = "reveal_tests.rs"]
mod tests;
