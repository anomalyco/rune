//! Test-only forwarders called directly on `Runtime<S>` inside unit tests.

use super::*;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn set_focus(&mut self, path: Option<String>, keyboard: bool) -> bool {
        let (core, mut app) = self.split_mut();
        core.set_focus(&mut app, path, keyboard)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn transaction(&self) -> Tx {
        let (core, app) = self.split();
        core.transaction(&app)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn commit(&mut self, tx: &Tx) {
        let (core, mut app) = self.split_mut();
        core.commit(&mut app, tx);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn apply(&mut self, measured: Measured, tx: &Tx) {
        let (core, mut app) = self.split_mut();
        core.apply(&mut app, measured, tx);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn measure(&mut self, tx: &Tx) -> Measured {
        let (core, app) = self.split_mut();
        core.measure(&app, tx)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn commit_kind(&self, tx: &Tx) -> relayout::CommitKind { self.core().commit_kind(tx) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn build(&mut self) -> bool { hooks::paint::build(self.core_mut()) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn capture_text_flight(&mut self, source: String, target: String) {
        let c = self.core_mut();
        c.ensure_released_text_for_selector(&source, false);
        c.motion.capture_text_flight(&c.tree, c.tree.geom(&c.commit.layout), &mut c.paint, &mut c.text, c.env.scale, c.viewport, c.t, source, target);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn color(&self, id: NodeId, prop: Prop<Color>, rest: Color) -> Color { self.core().color(id, prop, rest) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn drawn_box(&self, i: usize) -> [f32; 4] { self.core().drawn_box(i) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn focused_key(&self) -> Option<String> { self.core().focused_key() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn focused_layout(&mut self) -> Option<TextLayout> { self.core_mut().focused_layout() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn highlight_visible(&self, i: usize) -> bool { self.core().highlight_visible(i) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn interaction_tracker(&mut self) -> &mut dyn std::any::Any { self.core_mut().interaction_tracker() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn is_exiting(&self, id: NodeId) -> bool { self.core().is_exiting(id) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn is_selectable(&self, i: usize) -> bool { self.core().is_selectable(i) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn link_boxes(&self, i: usize, rect: [f32; 4]) -> Vec<(usize, [f32; 4])> { self.core().link_boxes(i, rect) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn node(&self, path: &str) -> Option<&Node> { self.core().node(path) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn page_to(&mut self, i: usize, to: impl FnOnce(f64, f64, f64) -> f64) -> bool { self.core_mut().page_to(i, to) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn pointer_event(&self, i: usize, x: f32, y: f32) -> PointerEvent { self.core().pointer_event(i, x, y) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn prune_exited(&mut self) { self.core_mut().prune_exited(); }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn record_rewind(&mut self) {
        let c = self.core();
        c.motion.record_rewind(c.clock, c.viewport, &c.tree.nodes, &c.paint);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn retreating_shadows_empty(&self) -> bool {
        self.core().motion.retreating_shadows.is_empty()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn route_key_up(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let (core, mut app) = self.split_mut();
        core.route_key_up(&mut app, ev, tx)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn schedule_wakes_from(&mut self, now: f64, wakes: impl IntoIterator<Item = std::time::Duration>) {
        self.core_mut().schedule_wakes_from(now, wakes);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn scroll_at(&self, x: f32, y: f32) -> Option<NodeId> { self.core().scroll_at(x, y) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn scroll_at_axis(&self, x: f32, y: f32, horizontal: bool) -> Option<NodeId> { self.core().scroll_at_axis(x, y, horizontal) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn scroll_viewport(&self, key: &str) -> Option<usize> { self.core().scroll_viewport(key) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn secondary_target(&self, x: f32, y: f32) -> Option<&str> { self.core().secondary_target(x, y) }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn selection_menu(&mut self, path: &str, x: f32, y: f32) -> bool {
        let (core, app) = self.split_mut();
        core.selection_menu(&app, path, x, y, false)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn sync_selection_pins(&mut self) { self.core_mut().sync_selection_pins(); }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn touch_scroll_start(&mut self, x: f32, y: f32) -> Option<NodeId> { self.core_mut().touch_scroll_start(x, y).vertical }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn touch_scroll_pan(&mut self, x: f32, y: f32, horizontal: bool, vertical: Option<NodeId>) -> (Option<NodeId>, bool) {
        self.core_mut().touch_scroll_pan(x, y, horizontal, vertical)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn touch_scroll_move(&mut self, id: NodeId, d: f32) { self.core_mut().touch_scroll_move(id, d); }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn touch_scroll_end(&mut self, id: Option<NodeId>, velocity: f32) { self.core_mut().touch_scroll_end(id, velocity); }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn update_interaction(&mut self, held: Option<bool>) -> bool { self.core_mut().update_interaction(held) }

    #[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
    #[inline(always)]
    #[doc(hidden)] pub fn view_print(&self) -> live_check::ViewPrint { self.core().view_print() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn wheel_lost(&mut self) { self.core_mut().wheel_lost(); }

    #[cfg(all(any(test, feature = "test-helpers"), target_os = "macos"))]
    #[inline(always)]
    #[doc(hidden)] pub fn take_queued_pointer(&mut self) -> Vec<Option<Drag>> { self.core_mut().take_queued_pointer() }

    #[cfg(all(any(test, feature = "test-helpers"), target_os = "macos"))]
    #[inline(always)]
    #[doc(hidden)] pub fn end_click_run(&mut self) { self.core_mut().end_click_run(); }
}
