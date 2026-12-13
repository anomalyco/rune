//! Telling elements where layout and drawing put them: `El::on_layout`, `El::on_screen_layout`,
//! `El::on_drawn_layout` and `El::drawn_rect_into`.
use std::hash::{Hash, Hasher};

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
struct LayoutGate {
    commit_gen: u64,
    nodes_gen: u64,
    retained_splices: u64,
    no_exiting: bool,
    live_layout_gen: u64,
    scroll_hash: u64,
    scale_bits: u32,
    origin_bits: (u32, u32),
    zoom_bits: u32,
    viewport_bits: (u32, u32),
    quiet: bool,
    observer_count: usize,
    observer_sig: u64,
}

#[derive(Default)]
struct DrawnGate {
    active: bool,
    commit_gen: u64,
    nodes_gen: u64,
    retained_splices: u64,
    no_exiting: bool,
    live_layout_gen: u64,
    scale_bits: u32,
    quiet: bool,
    any_springing: bool,
    observer_sig: u64,
    rects: Vec<Option<[u32; 4]>>,
}

/// Compact identity + epoch (+ optional target-rect) signature across an observer list so
/// isolated `CommitKind::Retained` splices that touch zero observers keep observer gates valid.
#[inline]
pub(in crate::runtime) fn observer_nodes_sig(
    observers: &[usize],
    nodes: &[Node],
    include_target: bool,
) -> u64 {
    let mut h = rune_motion::Fx::default();
    observers.len().hash(&mut h);
    for &i in observers {
        let n = &nodes[i];
        n.id.0.hash(&mut h);
        n.epoch.hash(&mut h);
        if include_target {
            n.target.map(f32::to_bits).hash(&mut h);
        }
    }
    h.finish()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime) struct VisibleInput {
    drawn: [u32; 4],
    clip: [u32; 4],
    root_drawn: [u32; 4],
    inter_clip: [u32; 4],
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VisibleInput>() <= 68);

impl VisibleInput {
    const FLAG_OPAQUE: u8 = 1 << 0;
    const FLAG_HAS_DRAWN: u8 = 1 << 1;
    const FLAG_HAS_ROOT_DRAWN: u8 = 1 << 2;
    const FLAG_HAS_INTER_CLIP: u8 = 1 << 3;

    #[inline]
    pub(in crate::runtime) const fn new(
        drawn: Option<[u32; 4]>,
        clip: [u32; 4],
        opaque: bool,
        root_drawn: Option<[u32; 4]>,
        inter_clip: Option<[u32; 4]>,
    ) -> Self {
        let mut flags = if opaque { Self::FLAG_OPAQUE } else { 0 };
        let drawn = match drawn {
            Some(v) => {
                flags |= Self::FLAG_HAS_DRAWN;
                v
            }
            None => [0; 4],
        };
        let root_drawn = match root_drawn {
            Some(v) => {
                flags |= Self::FLAG_HAS_ROOT_DRAWN;
                v
            }
            None => [0; 4],
        };
        let inter_clip = match inter_clip {
            Some(v) => {
                flags |= Self::FLAG_HAS_INTER_CLIP;
                v
            }
            None => [0; 4],
        };
        Self {
            drawn,
            clip,
            root_drawn,
            inter_clip,
            flags,
        }
    }

    #[inline]
    pub(in crate::runtime) const fn drawn(&self) -> Option<[u32; 4]> {
        if self.flags & Self::FLAG_HAS_DRAWN != 0 {
            Some(self.drawn)
        } else {
            None
        }
    }

    #[inline]
    pub(in crate::runtime) const fn clip(&self) -> [u32; 4] {
        self.clip
    }

    #[inline]
    pub(in crate::runtime) const fn opaque(&self) -> bool {
        self.flags & Self::FLAG_OPAQUE != 0
    }

    #[inline]
    pub(in crate::runtime) const fn root_drawn(&self) -> Option<[u32; 4]> {
        if self.flags & Self::FLAG_HAS_ROOT_DRAWN != 0 {
            Some(self.root_drawn)
        } else {
            None
        }
    }

    #[inline]
    pub(in crate::runtime) const fn inter_clip(&self) -> Option<[u32; 4]> {
        if self.flags & Self::FLAG_HAS_INTER_CLIP != 0 {
            Some(self.inter_clip)
        } else {
            None
        }
    }
}

#[derive(Default)]
pub(in crate::runtime) struct VisibleGate {
    pub(in crate::runtime) active: bool,
    pub(in crate::runtime) commit_gen: u64,
    pub(in crate::runtime) nodes_gen: u64,
    pub(in crate::runtime) retained_splices: u64,
    pub(in crate::runtime) no_exiting: bool,
    pub(in crate::runtime) observer_sig: u64,
    pub(in crate::runtime) page_top_bits: u32,
    pub(in crate::runtime) page_view_bits: u32,
    pub(in crate::runtime) vp_w_bits: u32,
    pub(in crate::runtime) scale_bits: u32,
    pub(in crate::runtime) entries: Vec<VisibleInput>,
}

/// Cached per-frame observer stamps used to skip `report_layout`, `report_drawn`, and
/// `report_visible` `HashMap` rebuilds on frames whose observer inputs did not change.
#[derive(Default)]
pub(in crate::runtime) struct ReportGates {
    layout: Option<LayoutGate>,
    screen: Option<LayoutGate>,
    drawn: DrawnGate,
    pub(in crate::runtime) visible: VisibleGate,
    #[cfg(test)]
    pub(in crate::runtime) layout_passes: usize,
    #[cfg(test)]
    pub(in crate::runtime) screen_layout_passes: usize,
    #[cfg(test)]
    pub(in crate::runtime) drawn_passes: usize,
    #[cfg(test)]
    pub(in crate::runtime) visible_passes: usize,
}

impl ReportGates {
    /// Trims oversized observer-input scratch buffers at rest without discarding active entries.
    pub(in crate::runtime) fn rest(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.drawn.rects, 32);
        crate::runtime::rest::shrink_vec(&mut self.visible.entries, 32);
    }
}

#[inline]
fn scroll_offsets_hash(scrolls: &HashMap<NodeId, ScrollState>) -> u64 {
    if scrolls.is_empty() {
        return 0;
    }
    let mut sum = 0u64;
    let mut xor = 0u64;
    for (&id, st) in scrolls {
        let mut h = rune_motion::Fx::default();
        id.0.hash(&mut h);
        st.offset.to_bits().hash(&mut h);
        st.x.shift().to_bits().hash(&mut h);
        let v = h.finish();
        sum = sum.wrapping_add(v);
        xor ^= v.rotate_left(17);
    }
    (scrolls.len() as u64).rotate_left(32) ^ sum ^ xor
}

impl RuntimeCore {
    /// Queues `on_layout` and `on_screen_layout` for elements whose laid-out rect changed (or
    /// that were just laid out).
    pub(in crate::runtime) fn report_layout(&mut self) {
        let quiet = !self.layout_feedback_open();
        let mut scroll_hash = None;
        self.report_rects(quiet, false, &mut scroll_hash);
        self.report_rects(quiet, true, &mut scroll_hash);
    }

    /// The host's window content moved to `origin`, its top-left in global screen points.
    /// Queues `on_screen_layout` for the elements that moved with it; true when it queued any,
    /// so the host draws a frame to deliver them. A window move is outside feedback, like a
    /// scroll, so it reopens layout feedback (see the module docs).
    pub(crate) fn set_window_origin(&mut self, origin: (f32, f32)) -> bool {
        if !self.host.set_window_origin(origin) {
            return false;
        }
        self.commit.step_feedback(FeedbackEvent::Reopened);
        let mut scroll_hash = None;
        self.report_rects(false, true, &mut scroll_hash)
    }

    /// Queues `on_drawn_layout` for elements whose drawn rect moved or whose display scale
    /// changed since it last reported, once their own and their ancestors' springs rest. A move
    /// its laid-out rect explains is layout feedback and falls quiet with the rest of it; one it
    /// doesn't (a live value) always reports, as scrolling reopens feedback. True when it queued
    /// any.
    pub(in crate::runtime) fn report_drawn(&mut self) -> bool {
        if !self.tree.has_drawn_layout() && self.commit.drawn_fired_empty() {
            return false;
        }
        let observers = self.node_lists();
        if observers.on_drawn_layout.is_empty() && self.commit.drawn_fired_empty() {
            return false;
        }
        let commit_gen = self.commit.commit_gen();
        let nodes_gen = self.tree.nodes_gen();
        let retained_splices = self.commit.retained.stats.splices;
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let no_exiting = self.scene.exiting().is_empty() && self.tree.nodes.len() == present_len;
        let live_layout_gen = self.frame.live_layout_gen;
        let quiet = !self.layout_feedback_open();
        let scale = self.env.scale.to_bits();
        let mut cached_sig: Option<u64> = None;
        {
            let gate = &self.tree.report_gates.drawn;
            let exact_tree = gate.commit_gen == commit_gen && gate.nodes_gen == nodes_gen;
            let base_ok = gate.active
                && !gate.any_springing
                && gate.live_layout_gen == live_layout_gen
                && gate.scale_bits == scale
                && gate.quiet == quiet
                && gate.rects.len() == observers.on_drawn_layout.len();
            let retained_hit = base_ok
                && !exact_tree
                && no_exiting
                && gate.no_exiting
                && commit_gen != gate.commit_gen
                && commit_gen.wrapping_sub(gate.commit_gen)
                    == retained_splices.wrapping_sub(gate.retained_splices)
                && *cached_sig.get_or_insert_with(|| {
                    observer_nodes_sig(&observers.on_drawn_layout, &self.tree.nodes, true)
                }) == gate.observer_sig;
            if base_ok
                && (exact_tree || retained_hit)
                && observers
                    .on_drawn_layout
                    .iter()
                    .zip(&gate.rects)
                    .all(|(&i, &prev)| self.paint.drawn.get(i).map(|r| r.map(f32::to_bits)) == prev)
            {
                if retained_hit {
                    let gate = &mut self.tree.report_gates.drawn;
                    gate.commit_gen = commit_gen;
                    gate.nodes_gen = nodes_gen;
                    gate.retained_splices = retained_splices;
                }
                return false;
            }
        }
        #[cfg(test)]
        {
            self.tree.report_gates.drawn_passes += 1;
        }
        let mut queued = false;
        let mut any_springing = false;
        let (last, mut fired) = self.commit.take_drawn_fired();
        for &i in &observers.on_drawn_layout {
            let n = &self.tree.nodes[i];
            if self.subtree_exiting(i) {
                continue;
            }
            let Some(&drawn) = self.paint.drawn.get(i) else {
                continue;
            };
            let id = n.id;
            if self.rect_springing(i) {
                any_springing = true;
                if let Some(old) = last.get(&id) {
                    fired.insert(id, *old);
                }
                continue;
            }
            let laid = self.tree.static_layout(i);
            let old = last.get(&id).copied();
            let rect_moved = moved(old.map(|o| o.0), Some(drawn));
            let scale_changed = old.is_some_and(|o| o.2 != scale);
            if !rect_moved && !scale_changed {
                fired.insert(id, old.unwrap_or((drawn, laid, scale)));
                continue;
            }
            let external = rect_moved && old.is_some_and(|(_, l, _)| !moved(Some(l), Some(laid)));
            if quiet && !external {
                fired.insert(id, (drawn, laid, scale));
                continue;
            }
            let path = n.path.clone();
            self.frame
                .queue
                .retain(|a| !matches!(a, Action::DrawnLayout(p, ..) if *p == path));
            self.frame
                .queue
                .push(Action::DrawnLayout(path.to_string(), drawn, external));
            fired.insert(id, (drawn, laid, scale));
            queued = true;
        }
        self.commit.set_drawn_fired(fired, last);
        let observer_sig = cached_sig.unwrap_or_else(|| {
            observer_nodes_sig(&observers.on_drawn_layout, &self.tree.nodes, true)
        });
        let gate = &mut self.tree.report_gates.drawn;
        gate.active = true;
        gate.commit_gen = commit_gen;
        gate.nodes_gen = nodes_gen;
        gate.retained_splices = retained_splices;
        gate.no_exiting = no_exiting;
        gate.live_layout_gen = live_layout_gen;
        gate.scale_bits = scale;
        gate.quiet = quiet;
        gate.any_springing = any_springing;
        gate.observer_sig = observer_sig;
        gate.rects.clear();
        gate.rects.extend(
            observers
                .on_drawn_layout
                .iter()
                .map(|&i| self.paint.drawn.get(i).map(|r| r.map(f32::to_bits))),
        );
        queued
    }

    /// Writes each element's drawn rect to its `El::drawn_rect_into` value, on every frame it
    /// moves (scrolls, glides and springs included), with no handler and no commit. True when
    /// one this window binds changed, so the next frame shows what follows it.
    pub(in crate::runtime) fn write_drawn_rects(&mut self) -> bool {
        if !self.tree.has_drawn_layout() {
            return false;
        }
        let lists = self.node_lists();
        if lists.drawn_rect.is_empty() && lists.reveal_caret.is_empty() {
            return false;
        }
        let mut wrote = false;
        for &i in &lists.drawn_rect {
            let Some(live) = self.tree.nodes[i]
                .handlers
                .get()
                .and_then(|h| h.drawn_rect.as_ref())
            else {
                continue;
            };
            if let Some(&drawn) = self.paint.drawn.get(i)
                && !self.subtree_exiting(i)
            {
                wrote |= live.set(drawn);
            }
        }
        self.sync_captured_drawn_rects_latest();
        for &i in &lists.reveal_caret {
            let Some(rect) = self.reveal_caret_of_node(i) else {
                continue;
            };
            if let Some(live) = self.tree.nodes[i]
                .handlers
                .get()
                .and_then(|h| h.reveal_caret.as_ref())
            {
                wrote |= live.set(rect);
            }
        }
        wrote && self.live_pending()
    }

    /// Whether a spring is moving node `i`'s drawn rect: its own, its anchor's, or an ancestor's.
    pub(in crate::runtime) fn rect_springing(&self, i: usize) -> bool {
        let store = self.scene.store();
        let n = &self.tree.nodes[i];
        self.motion
            .flights()
            .iter()
            .any(|f| f.lands(&n.path, n.key.as_deref()))
            || anchor_ancestors(&self.tree.nodes, i).any(|p| {
                let id = self.tree.nodes[p].id;
                store.is_animating(id, prop::FRAME)
                    || store.is_animating(id, prop::TRAVEL)
                    || store.is_animating(id, prop::PRESENCE)
                    || store.is_animating(id, prop::OFFSET)
                    || store.is_animating(id, prop::SCALE)
                    || store.is_animating(id, P_PRESS_SCALE)
                    || store.is_animating(id, P_HOVER_SCALE)
                    || store.is_animating(id, P_GROUP_SCALE)
                    || store.is_animating(id, P_PRESS_OX)
                    || store.is_animating(id, P_PRESS_OY)
                    || store.is_animating(id, P_SCALE)
                    || store.is_animating(id, P_W_FRAC)
                    || store.is_animating(id, P_H_FRAC)
                    || store.is_animating(id, P_LIVE_W)
                    || store.is_animating(id, P_LIVE_H)
                    || store.is_animating(id, prop::ROTATION)
                    || store.is_animating(id, P_ROTATE_Y)
                    || store.is_animating(id, P_ROTATE_X)
                    || self.motion.grows.get(&id).is_some_and(|g| g.moving())
                    || self.motion.stacks.get(&id).is_some_and(|s| s.moving)
                    || self
                        .scroll
                        .scrolls
                        .get(&id)
                        .is_some_and(|s| s.slack.height() != 0.0 || s.glide().is_some())
            })
    }

    /// Queues `on_layout`, or `on_screen_layout` when `screen`, for rects that moved (or, for
    /// `on_layout`, whose display scale changed); true when it queued any.
    fn report_rects(&mut self, quiet: bool, screen: bool, scroll_hash: &mut Option<u64>) -> bool {
        let observers = self.node_lists();
        let observers = if screen {
            &observers.on_screen_layout
        } else {
            &observers.on_layout
        };
        if observers.is_empty() && self.commit.layout_fired_empty(screen) {
            return false;
        }
        let ((ox, oy), k) = if screen {
            (self.host.window_origin(), self.host.zoom())
        } else {
            ((0.0, 0.0), 1.0)
        };
        let scale = self.env.scale.to_bits();
        let scroll_hash =
            *scroll_hash.get_or_insert_with(|| scroll_offsets_hash(&self.scroll.scrolls));
        let commit_gen = self.commit.commit_gen();
        let nodes_gen = self.tree.nodes_gen();
        let retained_splices = self.commit.retained.stats.splices;
        let present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let no_exiting = self.scene.exiting().is_empty() && self.tree.nodes.len() == present_len;
        let live_layout_gen = self.frame.live_layout_gen;
        let origin_bits = (ox.to_bits(), oy.to_bits());
        let zoom_bits = k.to_bits();
        let viewport_bits = (self.viewport.0.to_bits(), self.viewport.1.to_bits());
        let prev_gate = if screen {
            self.tree.report_gates.screen
        } else {
            self.tree.report_gates.layout
        };
        let mut cached_sig: Option<u64> = None;
        if let Some(mut prev) = prev_gate
            && prev.live_layout_gen == live_layout_gen
            && prev.scroll_hash == scroll_hash
            && prev.scale_bits == scale
            && prev.origin_bits == origin_bits
            && prev.zoom_bits == zoom_bits
            && prev.viewport_bits == viewport_bits
            && prev.quiet == quiet
        {
            if prev.commit_gen == commit_gen && prev.nodes_gen == nodes_gen {
                return false;
            }
            let retained_hit = no_exiting
                && prev.no_exiting
                && commit_gen != prev.commit_gen
                && commit_gen.wrapping_sub(prev.commit_gen)
                    == retained_splices.wrapping_sub(prev.retained_splices)
                && prev.observer_count == observers.len()
                && (!self.tree.has_above
                    || observers.iter().all(|&i| {
                        std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent())
                            .all(|p| self.tree.nodes[p].above.is_none())
                    }))
                && *cached_sig
                    .get_or_insert_with(|| observer_nodes_sig(observers, &self.tree.nodes, true))
                    == prev.observer_sig;
            if retained_hit {
                prev.commit_gen = commit_gen;
                prev.nodes_gen = nodes_gen;
                prev.retained_splices = retained_splices;
                if screen {
                    self.tree.report_gates.screen = Some(prev);
                } else {
                    self.tree.report_gates.layout = Some(prev);
                }
                return false;
            }
        }
        let observer_sig = cached_sig
            .unwrap_or_else(|| observer_nodes_sig(observers, &self.tree.nodes, true));
        let stamp = LayoutGate {
            commit_gen,
            nodes_gen,
            retained_splices,
            no_exiting,
            live_layout_gen,
            scroll_hash,
            scale_bits: scale,
            origin_bits,
            zoom_bits,
            viewport_bits,
            quiet,
            observer_count: observers.len(),
            observer_sig,
        };
        #[cfg(test)]
        if screen {
            self.tree.report_gates.screen_layout_passes += 1;
        } else {
            self.tree.report_gates.layout_passes += 1;
        }
        let (last, mut fired) = self.commit.take_layout_fired(screen);
        let mut queued = false;
        for &i in observers {
            let n = &self.tree.nodes[i];
            if self.subtree_exiting(i) {
                continue;
            }
            let id = n.id;
            let [x, y, w, h] = self.laid_out(&self.tree.nodes, i);
            let r = [x * k + ox, y * k + oy, w * k, h * k];
            let old = last.get(&id).copied();
            let scale_changed = !screen && old.is_some_and(|(_, s)| s != scale);
            let rect_changed = if !screen && n.handlers.on_layout_exact {
                old.is_none_or(|(prev, _)| {
                    prev.into_iter().zip(r).any(|(a, b)| (a - b).abs() > 0.0)
                })
            } else {
                moved(old.map(|(r, _)| r), Some(r))
            };
            if !quiet && (rect_changed || scale_changed) {
                let path = self.tree.nodes[i].path.clone();
                queued = true;
                if screen {
                    // Several moves between frames (a window drag) deliver only the latest.
                    self.frame
                        .queue
                        .retain(|a| !matches!(a, Action::ScreenLayout(p, _) if *p == path));
                    self.frame
                        .queue
                        .push(Action::ScreenLayout(path.to_string(), r));
                } else {
                    self.frame
                        .queue
                        .retain(|a| !matches!(a, Action::Layout(p, _) if *p == path));
                    self.frame.queue.push(Action::Layout(path.to_string(), r));
                }
            } else if let Some(old) = old.filter(|_| !quiet) {
                // Unchanged: keep the rect last reported, so drift below the threshold adds up.
                fired.insert(id, old);
                continue;
            }
            fired.insert(id, (r, scale));
        }
        self.commit.set_layout_fired(screen, fired, last);
        if screen {
            self.tree.report_gates.screen = Some(stamp);
        } else {
            self.tree.report_gates.layout = Some(stamp);
        }
        queued
    }
}

#[cfg(test)]
#[path = "fast_paths_tests.rs"]
mod fast_paths_tests;
