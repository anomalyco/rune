//! The runtime's side of interaction timing (`tooling::interaction`): naming the route and
//! control each input action reached, and finishing a timed frame once its host submits it.
#[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
use std::sync::Arc;

use super::*;

/// A keyed ancestor covering at least this share of the window is a page.
#[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
const PAGE_AREA: f32 = 0.5;

#[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
impl types::TreeState {
    /// The innermost keyed element around node `i`, `i` included, that covers a page's share
    /// of the window.
    fn page_of(&self, geom: types::NodeGeom<'_>, mut i: usize, viewport: (f32, f32)) -> Option<usize> {
        let area = (viewport.0 * viewport.1 * PAGE_AREA).max(1.0);
        loop {
            let n = self.node(i);
            let [x0, y0, x1, y1] = geom.target_tree(self, i);
            if n.key.is_some() && (x1 - x0) * (y1 - y0) >= area { return Some(i); }
            i = n.parent()?;
        }
    }

    /// The keyed subtrees with the most nodes the last commit rebuilt rather than reused from a
    /// `memo`, largest first; each the most specific keyed element holding nearly all of its
    /// count. Runs only for a slow interaction.
    fn rebuilt_subtrees(&self, reused_spans: &[(usize, usize)], mut label: impl FnMut(&str) -> Arc<str>) -> Vec<(Arc<str>, usize)> {
        let cap = self.slot_cap();
        let mut reused = vec![false; cap];
        for &(start, len) in reused_spans {
            for r in reused.iter_mut().skip(start).take(len) { *r = true; }
        }
        let mut count = vec![0usize; cap];
        for (i, _) in self.walk_nodes().filter(|&(i, _)| !reused[i]) {
            let mut at = Some(i);
            while let Some(j) = at {
                if self.node(j).key.is_some() { count[j] += 1; }
                at = self.parent_of(j);
            }
        }
        // The largest count among each keyed element's nearest keyed descendants.
        let mut inner = vec![0usize; cap];
        for (i, n) in self.walk_nodes() {
            if count[i] == 0 || n.key.is_none() { continue; }
            let mut at = n.parent();
            while let Some(j) = at {
                if self.node(j).key.is_some() { inner[j] = inner[j].max(count[i]); break; }
                at = self.parent_of(j);
            }
        }
        let mut top: Vec<usize> = self
            .walk_nodes()
            .filter(|&(i, n)| count[i] > 0 && n.key.is_some() && (inner[i] as f64) < 0.9 * count[i] as f64)
            .map(|(i, _)| i)
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut top, |&a, &b| (count[b], a) < (count[a], b));
        top.truncate(3);
        top.into_iter().map(|i| (label(&self.node(i).path), count[i])).collect()
    }
}

impl RuntimeCore {
    /// What `action` was, when timing is on and a person caused it; `None` for everything else
    /// (layout reports, timers, clipboard and dialog answers).
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers"))), allow(unused_variables))]
    #[doc(hidden)] pub fn interaction_note(&mut self, action: &Action) -> Option<crate::runtime::tooling_hooks::InteractionNote> {
        #[cfg(not(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers"))))]
        {
            None
        }
        #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
        {
        if !crate::runtime::tooling_hooks::interaction_on() { return None; }
        let focused = self.kbd.focus.path();
        let editing = || focused.and_then(|p| self.tree.index_of_path(p)).is_some_and(|i| self.tree.node(i).input.is_some());
        let (name, rank, path): (&'static str, u8, Option<&str>) = match action {
            Action::Press(p, ..) => ("on_press", 3, Some(p)),
            Action::DoublePress(p, ..) => ("on_double_press", 3, Some(p)),
            Action::SecondaryPress(p, ..) => ("on_secondary_press", 3, Some(p)),
            Action::PrimaryRepost(_) => ("on_press", 3, None),
            Action::SecondaryRepost { .. } => ("on_secondary_press", 3, None),
            Action::MiddlePress(p, ..) => ("on_middle_press", 3, Some(p)),
            Action::ModifiedPress(p, ..) => ("on_press_with", 3, Some(p)),
            Action::AnyPress(p, ..) => ("on_any_press", 2, Some(p)),
            Action::PressWithin(p, ..) => ("on_press_within", 2, Some(p)),
            Action::Link(p, ..) => ("on_link", 3, Some(p)),
            Action::LinkSecondary(p, ..) => ("on_link_secondary", 3, Some(p)),
            Action::Dismiss(p) => ("dismiss", 3, Some(p)),
            Action::ScrimWheelDismiss(p) => ("dismiss", 3, Some(p.as_str())),
            Action::Key { .. } | Action::Keymap(input::keymap::KeymapAction::Replay { .. } | input::keymap::KeymapAction::HostedKey { .. }) | Action::Physical(..) => (if editing() { "key_edit" } else { "key" }, 3, focused),
            Action::Keymap(input::keymap::KeymapAction::Dispatch(_)) => ("on_action", 3, focused),
            Action::Ime(_) | Action::EditCommands(_) | Action::FinishIme { .. } | Action::KeyboardEdit { .. } | Action::KeyboardClosed(_) => ("key_edit", 3, focused),
            Action::Paste(..) => ("paste", 3, focused),
            Action::Files(_) => ("on_drop_files", 3, None),
            Action::DragStart(p) => ("on_drag_start", 2, Some(p)),
            Action::Drag(p, ..) | Action::DragRepeat(p, ..) => ("on_drag", 2, Some(p)),
            Action::DragAction(p, _) => ("on_drag_action", 2, Some(p)),
            Action::DragEnd(p, _) => ("on_drag_end", 2, Some(p)),
            Action::LongPress(p, ..) => ("on_long_press", 3, Some(p)),
            Action::LongPressDrag(p, _) => ("on_long_press_drag", 2, Some(p)),
            Action::EdgeDrag(p, _) => ("on_edge_drag", 2, Some(p)),
            Action::Wheel(w) => ("on_wheel", 2, w.chain.as_deref().and_then(|c| c.first()).map(types::NodePath::as_str)),
            Action::WheelRepost(_) => ("on_wheel", 2, None),
            Action::Gesture(chain, _) => ("gesture", 2, chain.first().map(types::NodePath::as_str)),
            Action::Touch(ev) => ("on_touch", 2, ev.path()),
            Action::GestureArena(ev) => ("on_gesture_arena", 2, Some(ev.path.as_str())),
            Action::Hover(p) => ("on_hover", 1, Some(p)),
            Action::HoverChange(p, _) => ("on_hover_change", 1, Some(p)),
            Action::PressingChange(p, ..) => ("on_pressing_change", 2, Some(p)),
            Action::LinkHover(p, ..) => ("on_link_hover", 1, Some(p)),
            Action::TextHoverOffset(p, ..) => ("on_hover_offset", 1, Some(p)),
            Action::PointerMove(p, _) => ("on_pointer_move", 1, Some(p)),
            Action::PointerLockMotion(p, _) => ("pointer_lock", 1, Some(p)),
            _ => return None,
        };
        let at = path.and_then(|p| self.tree.index_of_path(p));
        let page = at.and_then(|i| self.tree.page_of(self.geom(), i, self.viewport)).map(|i| self.tree.node(i).path.as_str());
        let modal = self.active_modal().map(|i| self.tree.node(i).path.as_str());
        self.commit.watch.interaction.note(name, rank, path, page, modal)
        }
    }

    /// A frame starts.
    #[doc(hidden)] pub fn interaction_frame_begins(&mut self) {
        self.edit.reflow_caret = None;
        #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
        if crate::runtime::tooling_hooks::interaction_on() {
            let queued = !self.frame.queue.is_empty();
            let tree = &self.tree;
            let nodes_len = tree.live_len();
            let mut rebuilt = |spans: &[(usize, usize)], label: &mut dyn FnMut(&str) -> Arc<str>| {
                tree.rebuilt_subtrees(spans, label)
            };
            self.commit.watch.interaction.frame_begins(queued, nodes_len, &mut rebuilt);
        }
    }

    /// An action that `interaction_note` named ran its handlers from `started`.
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers"))), allow(unused_variables))]
    #[doc(hidden)] pub fn interaction_ran(&mut self, note: crate::runtime::tooling_hooks::InteractionNote, started: crate::time::Instant) {
        #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
        {
            let handler = started.elapsed();
            self.commit.watch.interaction.ran(note, crate::input::time::current(), started, handler);
        }
    }

    /// A commit in a timed frame reused `spans` of nodes from `memo`s.
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers"))), allow(unused_variables))]
    #[doc(hidden)] pub fn interaction_reused(&mut self, reused_count: usize) {
        #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
        {
            let mut iter = (reused_count > 0).then_some((0usize, reused_count)).into_iter();
            self.commit.watch.interaction.set_reused(&mut iter);
        }
    }

    /// The frame is built, ready for its host to draw.
    #[doc(hidden)] pub fn interaction_built(&mut self) {
        #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
        if crate::runtime::tooling_hooks::interaction_on() {
            self.commit.watch.interaction.built_and_send(self.stats.shaped, self.tree.live_len());
        }
    }

    /// The host submitted the frame's commands at `submitted`, to show at `presents_at` when a
    /// display link paces it.
    #[cfg_attr(not(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers"))), allow(unused_variables))]
    #[doc(hidden)] pub fn interaction_presented(&mut self, submitted: crate::time::Instant, presents_at: Option<crate::time::Instant>) {
        #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
        if crate::runtime::tooling_hooks::interaction_on() {
            let tree = &self.tree;
            let nodes_len = tree.live_len();
            let mut rebuilt = |spans: &[(usize, usize)], label: &mut dyn FnMut(&str) -> Arc<str>| {
                tree.rebuilt_subtrees(spans, label)
            };
            self.commit.watch.interaction.finish_and_send(submitted, presents_at, nodes_len, &mut rebuilt);
        }
    }

    /// The process is about to exit: sends what's counted and waits briefly for it to go.
    #[doc(hidden)] pub fn interaction_flush(&mut self) {
        #[cfg(any(feature = "tooling", feature = "devtools", any(test, feature = "test-helpers")))]
        if crate::runtime::tooling_hooks::interaction_on() {
            let tree = &self.tree;
            let nodes_len = tree.live_len();
            let mut rebuilt = |spans: &[(usize, usize)], label: &mut dyn FnMut(&str) -> Arc<str>| {
                tree.rebuilt_subtrees(spans, label)
            };
            self.commit.watch.interaction.flush_and_send(nodes_len, &mut rebuilt);
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn interaction_tracker(&mut self) -> &mut dyn std::any::Any { self.commit.watch.interaction.as_any_mut() }
}
