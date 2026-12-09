//! Telling elements where layout and drawing put them: `El::on_layout`, `El::on_screen_layout`,
//! `El::on_drawn_layout` and `El::drawn_rect_into`.
use super::*;

impl RuntimeCore {
    /// Queues `on_layout` and `on_screen_layout` for elements whose laid-out rect changed (or
    /// that were just laid out).
    pub(in crate::runtime) fn report_layout(&mut self) {
        let quiet = !self.layout_feedback_open();
        self.report_rects(quiet, false);
        self.report_rects(quiet, true);
    }

    /// The host's window content moved to `origin`, its top-left in global screen points.
    /// Queues `on_screen_layout` for the elements that moved with it; true when it queued any,
    /// so the host draws a frame to deliver them. A window move is outside feedback, like a
    /// scroll, so it reopens layout feedback (see the module docs).
    pub(crate) fn set_window_origin(&mut self, origin: (f32, f32)) -> bool {
        if !self.host.set_window_origin(origin) { return false; }
        self.commit.step_feedback(FeedbackEvent::Reopened);
        self.report_rects(false, true)
    }

    /// Queues `on_drawn_layout` for elements whose drawn rect moved or whose display scale
    /// changed since it last reported, once their own and their ancestors' springs rest. A move
    /// its laid-out rect explains is layout feedback and falls quiet with the rest of it; one it
    /// doesn't (a live value) always reports, as scrolling reopens feedback. True when it queued
    /// any.
    pub(in crate::runtime) fn report_drawn(&mut self) -> bool {
        if !self.tree.has_drawn_layout() && self.commit.drawn_fired_empty() { return false; }
        let observers = self.node_lists();
        if observers.on_drawn_layout.is_empty() && self.commit.drawn_fired_empty() { return false; }
        let mut queued = false;
        let quiet = !self.layout_feedback_open();
        let scale = self.env.scale.to_bits();
        let (last, mut fired) = self.commit.take_drawn_fired();
        for &i in &observers.on_drawn_layout {
            let n = &self.tree.nodes[i];
            if self.subtree_exiting(i) { continue; }
            let Some(&drawn) = self.paint.drawn.get(i) else { continue };
            let id = n.id;
            if self.rect_springing(i) {
                if let Some(old) = last.get(&id) { fired.insert(id, *old); }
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
            self.frame.queue.retain(|a| !matches!(a, Action::DrawnLayout(p, ..) if *p == path));
            self.frame.queue.push(Action::DrawnLayout(path.to_string(), drawn, external));
            fired.insert(id, (drawn, laid, scale));
            queued = true;
        }
        self.commit.set_drawn_fired(fired, last);
        queued
    }

    /// Writes each element's drawn rect to its `El::drawn_rect_into` value, on every frame it
    /// moves (scrolls, glides and springs included), with no handler and no commit. True when
    /// one this window binds changed, so the next frame shows what follows it.
    pub(in crate::runtime) fn write_drawn_rects(&mut self) -> bool {
        if !self.tree.has_drawn_layout() { return false; }
        let mut wrote = false;
        for (i, n) in self.tree.nodes.iter().enumerate() {
            let Some(live) = n.handlers.get().and_then(|h| h.drawn_rect.as_ref()) else { continue };
            if let Some(&drawn) = self.paint.drawn.get(i) && !self.subtree_exiting(i) { wrote |= live.set(drawn); }
        }
        wrote && self.live_pending()
    }

    /// Whether a spring is moving node `i`'s drawn rect: its own, its anchor's, or an ancestor's.
    pub(in crate::runtime) fn rect_springing(&self, i: usize) -> bool {
        let store = self.scene.store();
        let n = &self.tree.nodes[i];
        self.motion.flights().iter().any(|f| f.lands(&n.path, n.key.as_deref()))
            || anchor_ancestors(&self.tree.nodes, i).any(|p| {
                let id = self.tree.nodes[p].id;
                store.is_animating(id, prop::FRAME) || store.is_animating(id, prop::TRAVEL) || store.is_animating(id, prop::PRESENCE)
                    || store.is_animating(id, prop::OFFSET) || store.is_animating(id, prop::SCALE) || store.is_animating(id, P_PRESS_SCALE) || store.is_animating(id, P_HOVER_SCALE) || store.is_animating(id, P_GROUP_SCALE) || store.is_animating(id, P_PRESS_OX) || store.is_animating(id, P_PRESS_OY)
                    || store.is_animating(id, P_SCALE) || store.is_animating(id, P_W_FRAC) || store.is_animating(id, P_H_FRAC) || store.is_animating(id, P_LIVE_W) || store.is_animating(id, P_LIVE_H) || store.is_animating(id, prop::ROTATION) || store.is_animating(id, P_ROTATE_Y)
                    || self.motion.grows.get(&id).is_some_and(|g| g.moving())
                    || self.motion.stacks.get(&id).is_some_and(|s| s.moving)
                    || self.scroll.scrolls.get(&id).is_some_and(|s| s.slack.height() != 0.0 || s.glide().is_some())
            })
    }

    /// Queues `on_layout`, or `on_screen_layout` when `screen`, for rects that moved (or, for
    /// `on_layout`, whose display scale changed); true when it queued any.
    fn report_rects(&mut self, quiet: bool, screen: bool) -> bool {
        let observers = self.node_lists();
        let observers = if screen { &observers.on_screen_layout } else { &observers.on_layout };
        if observers.is_empty() && self.commit.layout_fired_empty(screen) { return false; }
        let (last, mut fired) = self.commit.take_layout_fired(screen);
        // On screen, the view's points are the window's over its zoom.
        let ((ox, oy), k) = if screen { (self.host.window_origin(), self.host.zoom()) } else { ((0.0, 0.0), 1.0) };
        let scale = self.env.scale.to_bits();
        let mut queued = false;
        for &i in observers {
            let n = &self.tree.nodes[i];
            if self.subtree_exiting(i) { continue; }
            let id = n.id;
            let [x, y, w, h] = self.laid_out(&self.tree.nodes, i);
            let r = [x * k + ox, y * k + oy, w * k, h * k];
            let old = last.get(&id).copied();
            let scale_changed = !screen && old.is_some_and(|(_, s)| s != scale);
            if !quiet && (moved(old.map(|(r, _)| r), Some(r)) || scale_changed) {
                let path = self.tree.nodes[i].path.clone();
                queued = true;
                if screen {
                    // Several moves between frames (a window drag) deliver only the latest.
                    self.frame.queue.retain(|a| !matches!(a, Action::ScreenLayout(p, _) if *p == path));
                    self.frame.queue.push(Action::ScreenLayout(path.to_string(), r));
                } else {
                    self.frame.queue.retain(|a| !matches!(a, Action::Layout(p, _) if *p == path));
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
        queued
    }
}
