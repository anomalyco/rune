//! Test-only forwarders called directly on `Runtime<S>` inside unit tests.

use super::*;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn set_focus(&mut self, path: Option<String>, keyboard: bool) -> bool {
        let (core, mut app) = self.split_mut();
        core.set_focus(&mut app, path, keyboard)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn transaction(&self) -> Tx {
        let (core, app) = self.split();
        core.transaction(&app)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn commit(&mut self, tx: &Tx) {
        let (core, mut app) = self.split_mut();
        core.commit(&mut app, tx);
    }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn apply(&mut self, measured: Measured, tx: &Tx) {
        let (core, mut app) = self.split_mut();
        core.apply(&mut app, measured, tx);
    }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn measure(&mut self, tx: &Tx) -> Measured {
        let (core, app) = self.split_mut();
        core.measure(&app, tx)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn commit_kind(&self, tx: &Tx) -> relayout::CommitKind { self.core().commit_kind(tx) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn build(&mut self) -> bool { self.core_mut().build() }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn capture_text_flight(&mut self, source: String, target: String) {
        let c = self.core_mut();
        c.motion.capture_text_flight(&c.tree.nodes, &c.tree.tables, &mut c.paint, &mut c.text, c.env.scale, c.viewport, c.t, source, target);
    }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn color(&self, id: NodeId, prop: Prop<Color>, rest: Color) -> Color { self.core().color(id, prop, rest) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn drawn_box(&self, i: usize) -> [f32; 4] { self.core().drawn_box(i) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn focused_key(&self) -> Option<String> { self.core().focused_key() }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn focused_layout(&mut self) -> Option<TextLayout> { self.core_mut().focused_layout() }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn highlight_visible(&self, i: usize) -> bool { self.core().highlight_visible(i) }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn interaction_tracker(&mut self) -> &mut crate::tooling::interaction::Tracker { self.core_mut().interaction_tracker() }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn is_exiting(&self, id: NodeId) -> bool { self.core().is_exiting(id) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn is_selectable(&self, i: usize) -> bool { self.core().is_selectable(i) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn link_boxes(&self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> { self.core().link_boxes(i, rect) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn node(&self, path: &str) -> Option<&Node> { self.core().node(path) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn page_to(&mut self, i: usize, to: impl FnOnce(f64, f64, f64) -> f64) -> bool { self.core_mut().page_to(i, to) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn pointer_event(&self, i: usize, x: f32, y: f32) -> PointerEvent { self.core().pointer_event(i, x, y) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn prune_exited(&mut self) { self.core_mut().prune_exited(); }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn record_rewind(&mut self) {
        let c = self.core();
        c.motion.record_rewind(c.clock, c.viewport, &c.tree.nodes, &c.paint);
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn retreating_shadows_empty(&self) -> bool {
        self.core().motion.retreating_shadows.is_empty()
    }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn route_key_up(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let (core, mut app) = self.split_mut();
        core.route_key_up(&mut app, ev, tx)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn schedule_wakes_from(&mut self, now: f64, wakes: impl IntoIterator<Item = std::time::Duration>) {
        self.core_mut().schedule_wakes_from(now, wakes);
    }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn scroll_at(&self, x: f32, y: f32) -> Option<NodeId> { self.core().scroll_at(x, y) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn scroll_at_axis(&self, x: f32, y: f32, horizontal: bool) -> Option<NodeId> { self.core().scroll_at_axis(x, y, horizontal) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn scroll_viewport(&self, key: &str) -> Option<usize> { self.core().scroll_viewport(key) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn secondary_target(&self, x: f32, y: f32) -> Option<&str> { self.core().secondary_target(x, y) }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn selection_menu(&mut self, path: &str, x: f32, y: f32) -> bool {
        let (core, app) = self.split_mut();
        core.selection_menu(&app, path, x, y, false)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn sync_selection_pins(&mut self) { self.core_mut().sync_selection_pins(); }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn touch_scroll_start(&mut self, x: f32, y: f32) -> Option<NodeId> { self.core_mut().touch_scroll_start(x, y).vertical }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn touch_scroll_pan(&mut self, x: f32, y: f32, horizontal: bool, vertical: Option<NodeId>) -> (Option<NodeId>, bool) {
        self.core_mut().touch_scroll_pan(x, y, horizontal, vertical)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn touch_scroll_move(&mut self, id: NodeId, d: f32) { self.core_mut().touch_scroll_move(id, d); }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn touch_scroll_end(&mut self, id: Option<NodeId>, velocity: f32) { self.core_mut().touch_scroll_end(id, velocity); }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn update_interaction(&mut self, held: Option<bool>) -> bool { self.core_mut().update_interaction(held) }

    #[cfg(all(test, debug_assertions))]
    #[inline(always)]
    pub(in crate::runtime) fn view_print(&self) -> live_check::ViewPrint { self.core().view_print() }

    #[cfg(test)]
    #[inline(always)]
    pub(in crate::runtime) fn wheel_lost(&mut self) { self.core_mut().wheel_lost(); }

    #[cfg(all(test, target_os = "macos"))]
    #[inline(always)]
    pub(crate) fn take_queued_pointer(&mut self) -> Vec<Option<Drag>> { self.core_mut().take_queued_pointer() }

    #[cfg(all(test, target_os = "macos"))]
    #[inline(always)]
    pub(crate) fn end_click_run(&mut self) { self.core_mut().end_click_run(); }
}
