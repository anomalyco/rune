//! Execution of synthetic subtree-scoped pointer gestures queued by [`Tx::point_in`],
//! [`Tx::press_in`], and [`Tx::drag_in`].

use std::rc::Rc;

use crate::el::tx::ScopedPointer;

use super::*;

impl RuntimeCore {
    /// Resolves `within` as a live element path, key, or key path.
    fn resolve_scoped_root(&self, within: &str) -> Option<usize> {
        if within.is_empty() {
            return None;
        }
        self.live_index(within)
            .or_else(|| crate::runtime::key_index::scan_first_present_in_tree(&self.tree, None, within))
            .filter(|&i| self.tree.is_alive(i) && !self.subtree_exiting(i) && !self.tree.node(i).inert())
    }

    /// Topmost live, non-exiting, non-inert hit inside `root` at window point `(x, y)`.
    /// Elements outside `root` (including overlays drawn above it) are ignored.
    fn top_hit_within(&self, root: usize, x: f32, y: f32) -> Option<usize> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        self.find_packed_hit_at(x, y, |e, qx, qy| {
            if e.node_idx == u32::MAX || !self.hit_entry_contains(e, qx, qy) {
                return None;
            }
            let i = e.node_idx as usize;
            if !self.tree.is_alive(i)
                || !self.node_holds(root, i)
                || self.subtree_exiting(i)
                || self.tree.node(i).inert()
            {
                return None;
            }
            Some(i)
        })
    }

    fn scoped_transaction(&mut self, app: &mut dyn AppDriver, tag: Option<&Rc<str>>) -> Tx {
        let mut one = self.transaction(app);
        if let Some(tag) = tag {
            one.cold_mut().input_tag = Some(Rc::clone(tag));
        }
        one
    }

    /// Strips native dialog, menu, URL, and external-open requests produced by a synthetic handler
    /// while `suppress_offscreen_dialogs` is active, then merges `one` into `tx`.
    fn finish_scoped_tx(&mut self, tx: &mut Tx, mut one: Tx) -> bool {
        let urls = if let Some(cold) = one.cold.as_deref_mut() {
            cold.popups.clear();
            cold.file_dialogs.clear();
            cold.shares.clear();
            cold.auth_sessions.clear();
            cold.user_presence.clear();
            cold.payments.clear();
            cold.open_paths.clear();
            cold.open_with_paths.clear();
            cold.trash_paths.clear();
            cold.quick_look_paths.clear();
            cold.look_ups.clear();
            std::mem::take(&mut cold.open_urls)
        } else {
            Vec::new()
        };
        if !urls.is_empty() {
            self.open_urls(urls);
        }
        let shared = !one.stays_local();
        super::action::queue::merge(tx, one);
        shared
    }

    /// Dispatches `on_pointer_move` to the topmost hit at `at` inside `root` and its enclosing
    /// ancestors up to `root`, using the synthetic `pressing` state rather than the user's real
    /// pointer buttons. Returns `(any_ran, any_shared)`.
    fn run_scoped_pointer_move(
        &mut self,
        app: &mut dyn AppDriver,
        tx: &mut Tx,
        root: usize,
        at: [f32; 2],
        pressing: bool,
        tag: Option<&Rc<str>>,
    ) -> (bool, bool) {
        let [x, y] = at;
        let Some(top) = self.top_hit_within(root, x, y) else {
            return (false, false);
        };
        let mut targets = Vec::new();
        let mut cur = Some(top);
        while let Some(i) = cur {
            if self.subtree_exiting(i) || self.tree.node(i).inert() {
                break;
            }
            if let Some(f) = self.tree.node(i).handlers.on_pointer_move.clone() {
                let mut ev = self.pointer_event(i, x, y).with_touch(false);
                ev.pressing = pressing;
                targets.push((f, ev));
            }
            if i == root {
                break;
            }
            cur = self.tree.node(i).parent();
        }
        let (mut ran, mut shared) = (false, false);
        for (f, ev) in targets {
            let mut one = self.scoped_transaction(app, tag);
            f(app.states(), ev, &mut one);
            ran = true;
            shared |= self.finish_scoped_tx(tx, one);
        }
        (ran, shared)
    }

    /// Runs all queued `Tx::point_in` / `Tx::press_in` / `Tx::drag_in` requests against the last
    /// built frame without modifying real pointer, hover, cursor, focus, or selection state.
    /// Returns `(any_ran, any_shared)`.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn run_scoped_pointers(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> (bool, bool) {
        let reqs = tx.take_cold(|cold| &mut cold.scoped_pointers);
        if reqs.is_empty() {
            return (false, false);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let _guard = rune_core::offscreen_latch::suppress_offscreen_dialogs();
        let (mut ran, mut shared) = (false, false);
        for req in reqs {
            if self.is_panicked() {
                break;
            }
            match req {
                ScopedPointer::Point { within, at, tag } => {
                    let Some(root) = self.resolve_scoped_root(&within) else { continue };
                    let (r, s) = self.run_scoped_pointer_move(app, tx, root, at, false, tag.as_ref());
                    ran |= r;
                    shared |= s;
                }
                ScopedPointer::Press { within, at: [x, y], tag } => {
                    let Some(root) = self.resolve_scoped_root(&within) else { continue };
                    let Some(top) = self.top_hit_within(root, x, y) else { continue };
                    let (r, s) =
                        self.run_scoped_pointer_move(app, tx, root, [x, y], false, tag.as_ref());
                    ran |= r;
                    shared |= s;
                    let mut found = None;
                    let mut cur = Some(top);
                    while let Some(i) = cur {
                        if self.subtree_exiting(i) || self.tree.node(i).inert() {
                            break;
                        }
                        let h = &self.tree.node(i).handlers;
                        if h.on_press.is_some() || h.on_drag.is_some() {
                            found = Some(i);
                            break;
                        }
                        if i == root {
                            break;
                        }
                        cur = self.tree.node(i).parent();
                    }
                    let Some(i) = found else { continue };
                    if self.node_disabled(i) {
                        continue;
                    }
                    let (drag_fn, press_fn) = {
                        let n = self.tree.node(i);
                        let df = (!self.drags_out(n)).then(|| n.handlers.on_drag.clone()).flatten();
                        let pf = (!self.node_press_disabled(i)).then(|| n.handlers.on_press.clone()).flatten();
                        (df, pf)
                    };
                    if let Some(df) = drag_fn {
                        let mut d = self.down_drag(i, x, y, 1, false);
                        let mut one = self.scoped_transaction(app, tag.as_ref());
                        d.frame_id = one.frame_id;
                        df(app.states(), &mut d, &mut one);
                        ran = true;
                        shared |= self.finish_scoped_tx(tx, one);

                        d.phase = Phase::Up;
                        let mut one = self.scoped_transaction(app, tag.as_ref());
                        d.frame_id = one.frame_id;
                        df(app.states(), &mut d, &mut one);
                        shared |= self.finish_scoped_tx(tx, one);
                    }
                    if let Some(pf) = press_fn {
                        let mut point = self.pointer_event(i, x, y).with_touch(false);
                        point.pressing = false;
                        let mut one = self.scoped_transaction(app, tag.as_ref());
                        one.button = crate::PointerButton::Primary;
                        one.touch_tap = false;
                        one.press_point = Some(Box::new(point));
                        one.press_clicks = 1;
                        pf(app.states(), &mut one);
                        ran = true;
                        shared |= self.finish_scoped_tx(tx, one);
                    }
                }
                ScopedPointer::Drag { within, from: [fx, fy], to: [tx_p, ty_p], tag } => {
                    if !tx_p.is_finite() || !ty_p.is_finite() {
                        continue;
                    }
                    let Some(root) = self.resolve_scoped_root(&within) else { continue };
                    let Some(top) = self.top_hit_within(root, fx, fy) else { continue };
                    let mut found = None;
                    let mut cur = Some(top);
                    while let Some(i) = cur {
                        if self.subtree_exiting(i) || self.tree.node(i).inert() {
                            break;
                        }
                        if self.tree.node(i).handlers.on_drag.is_some() {
                            found = Some(i);
                            break;
                        }
                        if i == root {
                            break;
                        }
                        cur = self.tree.node(i).parent();
                    }
                    let mut drag = found
                        .filter(|&i| !self.node_disabled(i))
                        .and_then(|i| {
                            let n = self.tree.node(i);
                            let df = (!self.drags_out(n)).then(|| n.handlers.on_drag.clone()).flatten()?;
                            let d = self.down_drag(i, fx, fy, 1, false);
                            let [lx, ly] = self.to_local(i, tx_p, ty_p);
                            let to_screen = self.screen_at(tx_p, ty_p);
                            Some((df, d, lx, ly, to_screen))
                        });

                    let (r, s) =
                        self.run_scoped_pointer_move(app, tx, root, [fx, fy], false, tag.as_ref());
                    ran |= r;
                    shared |= s;

                    if let Some((df, d, _, _, _)) = &mut drag {
                        let mut one = self.scoped_transaction(app, tag.as_ref());
                        d.frame_id = one.frame_id;
                        df(app.states(), d, &mut one);
                        ran = true;
                        shared |= self.finish_scoped_tx(tx, one);
                    }

                    let (r, s) =
                        self.run_scoped_pointer_move(app, tx, root, [tx_p, ty_p], true, tag.as_ref());
                    ran |= r;
                    shared |= s;

                    if let Some((df, d, lx, ly, to_screen)) = &mut drag {
                        d.phase = Phase::Move;
                        d.x = *lx;
                        d.y = *ly;
                        d.dx = *lx - d.start_x;
                        d.dy = *ly - d.start_y;
                        d.window = [tx_p, ty_p];
                        d.screen = *to_screen;
                        let mut one = self.scoped_transaction(app, tag.as_ref());
                        one.commit = one.commit.instant();
                        d.frame_id = one.frame_id;
                        df(app.states(), d, &mut one);
                        shared |= self.finish_scoped_tx(tx, one);
                    }

                    let (r, s) =
                        self.run_scoped_pointer_move(app, tx, root, [tx_p, ty_p], false, tag.as_ref());
                    ran |= r;
                    shared |= s;

                    if let Some((df, d, _, _, _)) = &mut drag {
                        d.phase = Phase::Up;
                        let mut one = self.scoped_transaction(app, tag.as_ref());
                        d.frame_id = one.frame_id;
                        df(app.states(), d, &mut one);
                        shared |= self.finish_scoped_tx(tx, one);
                    }
                }
            }
        }
        (ran, shared)
    }
}
