//! Focus keys: default buttons, Tab, landmark cycling, group navigation and type-select.

use super::*;

impl RuntimeCore {
    /// The active key layer, if any: the last mounted, non-exiting, input-reachable node in tree
    /// order with `El::key_layer` or `El::key_layer_up`. Layers inside an `El::inert` subtree or
    /// behind an active modal are inactive.
    pub(in crate::runtime) fn active_key_layer(&self) -> Option<usize> {
        let ok = |i: usize| self.allowed(i) && !self.subtree_exiting(i) && !self.subtree_unmounted(i);
        if let Some(indices) = self.tree.fresh_input_indices() {
            return indices.key_layers.iter().rev().copied().find(|&i| ok(i));
        }
        (0..self.tree.nodes.len()).rev().find(|&i| {
            self.tree.nodes[i]
                .handlers
                .get()
                .is_some_and(|h| h.key_layer.is_some() || h.key_layer_up.is_some())
                && ok(i)
        })
    }

    /// Whether node `i` is `layer` or inside it.
    #[inline]
    pub(in crate::runtime) fn node_inside_layer(&self, i: usize, layer: usize) -> bool {
        path_inside(&self.tree.nodes, i, layer)
    }

    /// Whether the focused element (including a scrolled-out virtual input) is `layer` or inside it.
    pub(in crate::runtime) fn focus_inside_layer(&self, layer: usize) -> bool {
        let Some(p) = self.kbd.focus.path() else { return false };
        let Some(node) = self.tree.nodes.get(layer) else { return false };
        let root = node.path.as_str();
        p == root || root.is_empty() || (p.len() > root.len() && p.starts_with(root) && p.as_bytes()[root.len()] == b'/')
    }

    /// `El::on_key_preview` handlers on the focused element's allowed ancestors and the focused
    /// element itself, outermost first (DOM capture-phase `keydown` / WPF `PreviewKeyDown`).
    /// Runs for focused text fields too (including one scrolled out of a virtual list), stops at
    /// an active modal or inert boundary, and never runs on key-up.
    pub(in crate::runtime) fn element_key_preview(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx, layer_scope: Option<usize>) -> bool {
        let focused = self.focused_index();
        let i = match focused {
            Some(i) if self.can_focus(i) || (self.is_active_modal(i) && self.reachable(i)) => i,
            None if self.focused_input().is_some() => {
                let Some(path) = self.kbd.focus.path() else { return false };
                let Some(anc) = std::iter::successors(path.rsplit_once('/').map(|(head, _)| head), |p| p.rsplit_once('/').map(|(head, _)| head))
                    .find_map(|p| self.node_index(p))
                else {
                    return false;
                };
                if !self.reachable(anc) { return false; }
                anc
            }
            _ => return false,
        };
        // Step through a portal root's logical owner so `on_key_preview` aligns with `key_layer`
        // and `focus_within`, stopping at modal (`allowed`), exiting, or `layer_scope` boundaries.
        let len = self.tree.nodes.len();
        let mut handlers: Vec<_> = std::iter::successors(Some(i).filter(|&k| k < len), |&j| {
            crate::runtime::commit::portal::portal_owner_index(&self.tree, j)
                .or_else(|| self.tree.nodes.get(j)?.parent())
                .filter(|&p| p < len)
        })
            .take(len)
            .take_while(|&j| self.allowed(j) && !self.subtree_exiting(j) && layer_scope.is_none_or(|l| self.node_inside_layer(j, l)))
            .filter_map(|j| Some((j, self.tree.nodes[j].focus.key_preview.clone()?)))
            .collect();
        handlers.reverse();
        let can_target = focused == Some(i)
            && self.focused_input().is_none()
            && self.edit.focused_link_id(&self.tree.nodes[i]).is_none();
        let prev_on_focused = tx.key_on_focused;
        let mut took = false;
        for (j, f) in handlers {
            tx.key_on_focused = can_target && j == i;
            if Tx::took(f(app.states(), ev, tx), tx) {
                if self.is_node_local_only(j) { tx.local_only = true; }
                took = true;
                break;
            }
        }
        tx.key_on_focused = prev_on_focused;
        took
    }

    /// `El::on_key` handlers on the focused element and its ancestors, innermost first. A
    /// focused text field's keys stay its own.
    pub(in crate::runtime) fn element_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx, layer_scope: Option<usize>) -> bool {
        let Some(i) = self.focused_index() else { return false };
        if !self.can_focus(i) || self.focused_input().is_some() { return false; }
        let len = self.tree.nodes.len();
        let handlers: Vec<_> = std::iter::successors(Some(i).filter(|&k| k < len), |&j| {
            crate::runtime::commit::portal::portal_owner_index(&self.tree, j)
                .or_else(|| self.tree.nodes.get(j)?.parent())
                .filter(|&p| p < len)
        })
            .take(len)
            .take_while(|&j| self.allowed(j) && !self.subtree_exiting(j) && layer_scope.is_none_or(|l| self.node_inside_layer(j, l)))
            .filter_map(|j| Some((j, self.tree.nodes[j].focus.key.clone()?)))
            .collect();
        let rtl = std::mem::replace(&mut tx.key_rtl, self.tree.nodes[i].flow() == crate::el::Flow::Rtl);
        let can_target = self.edit.focused_link_id(&self.tree.nodes[i]).is_none();
        let prev_on_focused = tx.key_on_focused;
        let mut took = false;
        for (j, f) in handlers {
            tx.key_on_focused = can_target && j == i;
            if Tx::took(f(app.states(), ev, tx), tx) {
                if self.is_node_local_only(j) { tx.local_only = true; }
                took = true;
                break;
            }
        }
        tx.key_on_focused = prev_on_focused;
        tx.key_rtl = rtl;
        took
    }

    /// Runs `layer`'s `El::key_layer` handler, returning whether it consumed `ev`.
    pub(in crate::runtime) fn run_key_layer(&mut self, app: &mut dyn AppDriver, layer: usize, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(f) = self.tree.nodes[layer].handlers.get().and_then(|h| h.key_layer.clone()) else { return false };
        let rtl = std::mem::replace(&mut tx.key_rtl, self.tree.nodes[layer].flow() == crate::el::Flow::Rtl);
        let prev_on_focused = std::mem::replace(
            &mut tx.key_on_focused,
            self.focused_index() == Some(layer)
                && self.focused_input().is_none()
                && self.edit.focused_link_id(&self.tree.nodes[layer]).is_none(),
        );
        let took = Tx::took(f(app.states(), ev, tx), tx);
        tx.key_on_focused = prev_on_focused;
        tx.key_rtl = rtl;
        if took && self.is_node_local_only(layer) { tx.local_only = true; }
        took
    }

    /// Runs `layer`'s `El::key_layer_up` handler, logging and returning whether it consumed `ev`.
    pub(in crate::runtime) fn take_key_layer_up(&mut self, app: &mut dyn AppDriver, layer: usize, ev: &KeyEvent, tx: &mut Tx, secure: bool) -> bool {
        let Some(f) = self.tree.nodes[layer].handlers.get().and_then(|h| h.key_layer_up.clone()) else { return false };
        let rtl = std::mem::replace(&mut tx.key_rtl, self.tree.nodes[layer].flow() == crate::el::Flow::Rtl);
        let took = Tx::took(f(app.states(), ev, tx), tx);
        tx.key_rtl = rtl;
        if took {
            if self.is_node_local_only(layer) { tx.local_only = true; }
            if secure { log_event!(self, "key-up [redacted]") } else { log_event!(self, "key-up {:?}", ev.key) }
        }
        took
    }

    /// Return with no modifiers presses the window's default button (`El::default_button`)
    /// unless the focused element takes Return itself. Text fields decide in `with_focused`.
    pub(in crate::runtime) fn default_button_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx, layer_scope: Option<usize>) -> bool {
        if self.kbd.focus.path().is_none() && self.focus_menu_bar_key(app, ev, tx) { return true; }
        if ev.key != Key::Enter || ev.mods != crate::Mods::default() { return false; }
        if self.focused_input().is_some() || self.focused_index().is_some_and(|i| self.takes_return(i)) { return false; }
        self.press_default_button_in(app, tx, layer_scope)
    }

    /// Presses the default button, if one is in reach (and inside `layer_scope`, when set); a
    /// held Return presses it once.
    pub(in crate::runtime) fn press_default_button_in(&mut self, app: &mut dyn AppDriver, tx: &mut Tx, layer_scope: Option<usize>) -> bool {
        let ok = |i: usize| self.reachable(i) && layer_scope.is_none_or(|l| self.node_inside_layer(i, l));
        let found = match self.tree.fresh_input_indices() {
            Some(indices) => indices.default_buttons.iter().rev().copied().find(|&i| ok(i)),
            None => (0..self.tree.nodes.len()).rev().find(|&i| {
                self.tree.nodes[i].focus.default
                    && self.tree.nodes[i].handlers.on_press.is_some()
                    && ok(i)
            }),
        };
        let Some(i) = found else { return false };
        if tx.key_repeat { tx.local_only = true; return true; }
        let f = self.tree.nodes[i].handlers.on_press.clone().unwrap();
        log_event!(self, "default {}", self.tree.nodes[i].path);
        f(app.states(), tx);
        if self.is_node_local_only(i) { tx.local_only = true; }
        true
    }

    /// Escape for the topmost open surface with `El::on_escape` (a popover) that an open modal
    /// allows (one inside it; one behind it is left to the modal's own Escape): mounted and not
    /// leaving, however far its entrance has come. True when one took it (a held Escape's
    /// repeats included, which do nothing more).
    pub(in crate::runtime) fn escape_surface(&mut self, app: &mut dyn AppDriver, tx: &mut Tx, layer_scope: Option<usize>) -> bool {
        let ok = |i: usize| {
            self.allowed(i)
                && !self.subtree_exiting(i)
                && !self.subtree_unmounted(i)
                && layer_scope.is_none_or(|l| self.node_inside_layer(i, l))
        };
        let order = self.paint.layer_paint_order();
        let order_pos = |i: usize| -> usize {
            if order.is_empty() {
                i
            } else {
                order.iter().position(|&idx| idx as usize == i).unwrap_or(i)
            }
        };
        let mut best: Option<(usize, i32, bool, usize)> = None;
        let mut consider = |i: usize| {
            if !ok(i) { return; }
            if self.tree.nodes[i].handlers.get().and_then(|h| h.on_escape.as_ref()).is_none() {
                return;
            }
            let explicit = crate::runtime::commit::portal::effective_escape_band(&self.tree, i);
            let rank = explicit.unwrap_or(crate::EscapeBand::DEFAULT).rank();
            let pos = order_pos(i);
            if best.is_none_or(|(_, br, _, bp)| (rank, pos) > (br, bp)) {
                best = Some((i, rank, explicit.is_some(), pos));
            }
        };
        match self.tree.fresh_input_indices() {
            Some(indices) => {
                for &i in &indices.escape_nodes {
                    consider(i);
                }
            }
            None => {
                for i in 0..self.tree.nodes.len() {
                    consider(i);
                }
            }
        }
        let Some((i, surface_rank, surface_explicit, _)) = best else { return false };
        if surface_explicit
            && let Some(modal_idx) = self.escape_modal()
            && let Some(modal_band) = crate::runtime::commit::portal::effective_escape_band(&self.tree, modal_idx)
            && modal_band.rank() > surface_rank
        {
            return false;
        }
        let Some(f) = self.tree.nodes[i].handlers.get().and_then(|h| h.on_escape.clone()) else {
            return false;
        };
        if tx.key_repeat { tx.local_only = true; return true; }
        log_event!(self, "escape {}", self.tree.nodes[i].path);
        f(app.states(), tx);
        if self.is_node_local_only(i) { tx.local_only = true; }
        true
    }

    /// Advances Rune's keyboard focus out of hosted `NativeView` `view` after the user tabbed past
    /// its last key view (`Forward`) or Shift+Tabbed before its first (`Backward`). Returns `true`
    /// when focus or pending handoff state changed and a repaint is warranted.
    pub(super) fn step_native_view_tab_out(
        &mut self,
        app: &mut dyn AppDriver,
        view: crate::NativeViewId,
        dir: crate::native_view::focus::FocusDir,
    ) -> bool {
        let back = dir.is_backward();
        let trap_modal = self.modal_tab_scope();
        let layer_scope = self.active_key_layer();
        let tab_ctx = crate::runtime::selectable::caret_browse::TabFilterCtx {
            trap_modal_path: trap_modal.map(|m| self.tree.nodes[m].path.to_string()),
            layer_scope_path: layer_scope.map(|l| self.tree.nodes[l].path.to_string()),
            option_tab: false,
        };
        let order = self.filtered_tab_order(&tab_ctx);
        if order.is_empty() {
            self.set_focus(app, None, true);
            self.kbd.native_view_focus.request_reclaim(Some(view));
            return true;
        }
        let matches_view = |idx: usize| {
            self.tree.nodes[idx]
                .native_view
                .as_ref()
                .is_some_and(|nv| nv.id() == view)
        };
        let host_pos = self
            .focused_index()
            .filter(|&fi| matches_view(fi))
            .and_then(|fi| order.iter().position(|&i| i == fi))
            .or_else(|| order.iter().rposition(|&i| matches_view(i)));
        let Some(pos) = host_pos else {
            self.kbd.native_view_focus.request_reclaim(Some(view));
            return false;
        };
        if order.len() == 1 {
            // Sole Tab stop in scope: wrap back into its first (or last) key view on next pass.
            self.kbd.native_view_focus.request_wrap_self(view, dir);
            return false;
        }
        let next = if back {
            (pos + order.len() - 1) % order.len()
        } else {
            (pos + 1) % order.len()
        };
        let target = if self.commit.defaults.tab_into_view {
            self.tab_into_view(&order, next, Some(order[pos]), back, &tab_ctx)
        } else {
            order[next]
        };
        if target == order[pos] {
            self.kbd.native_view_focus.request_wrap_self(view, dir);
            return false;
        }
        let mut tx = self.transaction(app);
        tx.local_only = true;
        if let Some(caret_host) = self
            .caret_row_stops_host_of(target)
            .filter(|&h| layer_scope.is_none_or(|l| path_inside(&self.tree.nodes, h, l)))
        {
            self.enter_caret_row_stops_host(app, caret_host, back, &tab_ctx, &mut tx);
        } else {
            self.kbd.native_view_focus.set_next_entry_dir(dir);
            self.focus_and_reveal_links(app, target, back, &mut tx);
        }
        self.finish_focus_tx(app, &mut tx);
        true
    }

    /// Tab stops filtered by the active modal trap, key layer, and keyboard navigation policy.
    pub(in crate::runtime) fn filtered_tab_order(&self, ctx: &crate::runtime::selectable::caret_browse::TabFilterCtx) -> Vec<usize> {
        let mut order = self.tab_order();
        if let Some(mp) = ctx.trap_modal_path.as_deref() && let Some(m) = self.live(mp) {
            order.retain(|&i| self.modal_own_member(m, i));
        }
        if let Some(lp) = ctx.layer_scope_path.as_deref() && let Some(layer) = self.live(lp) {
            order.retain(|&i| path_inside(&self.tree.nodes, i, layer));
        }
        if !self.kbd.tab_visits_all() && !ctx.option_tab {
            order.retain(|&i| self.tab_mode_admits(i, ctx.option_tab));
        }
        order
    }

    /// Whether node `i` is admitted under the active keyboard navigation policy.
    ///
    /// A control that owns its keyboard (`El::on_key`) is a list of its own;
    /// `El::tab_always(true)` opts an individual control (or roving focus group) in.
    pub(super) fn tab_mode_admits(&self, i: usize, option_tab: bool) -> bool {
        self.kbd.tab_visits_all()
            || option_tab
            || self.tree.nodes[i].input.is_some()
            || self.tree.nodes[i].native_view.as_ref().is_some_and(crate::NativeView::takes_tab_focus)
            || self.tree.nodes[i].focus.key.is_some()
            || self.tree.nodes[i].focus.tab_always
            || self.is_caret_browsing_node(&self.tree.nodes[i])
            || self.focus_group(i).is_some_and(|g| {
                LIST_ROLES.contains(&self.tree.nodes[g].role()) || self.tree.nodes[g].focus.tab_always
            })
    }

    /// Whether `cb_tx` asks to scroll (or halt) any ancestor scroll viewport of `target`.
    fn scroll_overrides_target(&self, cb_tx: &Tx, target: usize) -> bool {
        let Some(cold) = cb_tx.cold() else { return false };
        if !cold.scrolls() { return false; }
        let nodes = &self.tree.nodes;
        let hits_ancestor_viewport = |selector: &str| {
            let mut up = nodes[target].parent();
            while let Some(s) = up {
                if nodes[s].scroll.is_some() && nodes[s].named(selector) {
                    return true;
                }
                up = nodes[s].parent();
            }
            nodes.iter().enumerate()
                .position(|(i, n)| n.named(selector) && !self.subtree_exiting(i))
                .and_then(|i| {
                    std::iter::successors(Some(i), |&p| nodes[p].parent())
                        .find(|&p| nodes[p].scroll.is_some())
                })
                .is_some_and(|v| path_inside(nodes, target, v))
        };
        let reveal_hits_ancestor = |r: &crate::runtime::ScrollReveal| {
            if let Some(scope) = r.scope.as_deref()
                && !std::iter::successors(Some(target), |&p| nodes[p].parent())
                    .any(|p| nodes[p].named(scope))
            {
                return false;
            }
            if let Some(i) = nodes.iter().enumerate()
                .position(|(i, n)| n.named(&r.key) && !self.subtree_exiting(i))
            {
                return std::iter::successors(Some(i), |&p| nodes[p].parent())
                    .find(|&p| nodes[p].scroll.is_some())
                    .is_some_and(|v| path_inside(nodes, target, v));
            }
            // Unmounted virtual row key: treat as targeting `target`'s viewport (already
            // narrowed by `r.scope` above when specified).
            std::iter::successors(nodes[target].parent(), |&p| nodes[p].parent())
                .any(|p| nodes[p].scroll.is_some())
        };
        cold.scroll_offsets.iter().any(|r| hits_ancestor_viewport(&r.key))
            || cold.scroll_bottom.iter().any(|(k, _)| hits_ancestor_viewport(k))
            || cold.scroll_pages.iter().any(|(k, ..)| hits_ancestor_viewport(k))
            || cold.scroll_stops.iter().any(|k| hits_ancestor_viewport(k))
            || cold.scroll_to.iter().any(reveal_hits_ancestor)
    }

    /// Focuses element `target`, and scrolls it into view unless it reveals its own caret
    /// ([`El::reveal_caret_on_focus`]) or an `on_focus_change` / `on_focus_within_change` handler
    /// redirects focus (`Tx::focus*`, `Tx::blur`, `Tx::return_focus`,
    /// `Tx::restore_menu_return_focus`) or scrolls `target`'s viewport. Callback requests merge
    /// into `tx` so overrides take effect in the same frame, as Tab, F6 and arrow keys move focus.
    pub(in crate::runtime) fn focus_and_reveal(&mut self, app: &mut dyn AppDriver, target: usize, tx: &mut Tx) {
        self.focus_and_reveal_inner(app, target, link_focus::LinkFocusEntry::None, tx);
    }

    /// Like [`Self::focus_and_reveal`], entering `target`'s inline links from the start
    /// (`backward == false`) or end (`backward == true`) before focus callbacks run.
    pub(in crate::runtime) fn focus_and_reveal_links(&mut self, app: &mut dyn AppDriver, target: usize, backward: bool, tx: &mut Tx) {
        self.focus_and_reveal_inner(app, target, link_focus::LinkFocusEntry::Enter { backward }, tx);
    }

    fn focus_and_reveal_inner(&mut self, app: &mut dyn AppDriver, target: usize, link_entry: link_focus::LinkFocusEntry, tx: &mut Tx) {
        let path = self.tree.nodes[target].path.clone();
        let key = self.tree.nodes[target].key.clone();
        let reveal_caret = self.tree.nodes[target].input.as_ref().is_some_and(|i| i.reveal_caret_on_focus);
        let (_, _, cb_tx) = self.set_focus_collecting_with_links(app, Some(path.to_string()), true, true, link_entry);
        if let Some(mut cb_tx) = cb_tx {
            let cb_asked_focus = cb_tx.blur
                || cb_tx.cold().is_some_and(|c| {
                    c.focus_to.is_some()
                        || matches!(c.menu_return_focus, Some(crate::el::MenuReturnFocusOp::Restore))
                });
            let prev_req = self.kbd.focus_request.clone();
            self.latch_requests(app, &mut cb_tx);
            self.schedule_tx_wakes(&mut cb_tx);
            let redirected = (cb_asked_focus || self.kbd.focus_request != prev_req)
                && match &self.kbd.focus_request {
                    Some(focus_machine::FocusRequest::Blur) => true,
                    Some(focus_machine::FocusRequest::Focus(to, ..)) => {
                        to != &path && key.as_deref() != Some(to.as_str())
                    }
                    None => false,
                };
            let scrolled_viewport = self.scroll_overrides_target(&cb_tx, target);
            if !reveal_caret && !redirected && !scrolled_viewport {
                tx.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::into_view(None, path.to_string()));
            }
            merge(tx, cb_tx);
        } else if !reveal_caret {
            tx.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::into_view(None, path.to_string()));
        }
    }

    /// Preferred initial focus target inside landmark `mark` when F6 enters it with no live
    /// remembered control: the first Tab stop owned by `mark` marked with
    /// [`crate::El::landmark_entry`] (or belonging to a [`crate::El::focus_group`] marked with it),
    /// else the first focusable descendant owned by `mark` marked with it. Descendants inside a
    /// nested landmark belong to that inner landmark and do not claim `mark`.
    fn landmark_entry_in(&self, mark: usize, order: &[usize]) -> Option<usize> {
        let nodes = &self.tree.nodes;
        let in_mark = |j: usize| landmark_of(nodes, j) == Some(mark);
        order
            .iter()
            .copied()
            .find(|&j| {
                in_mark(j)
                    && (nodes[j].focus.landmark_entry
                        || self
                            .focus_group(j)
                            .is_some_and(|g| nodes[g].focus.landmark_entry && in_mark(g)))
            })
            .or_else(|| {
                (0..nodes.len())
                    .find(|&j| nodes[j].focus.landmark_entry && self.can_focus(j) && in_mark(j))
            })
    }

    /// F6 (Shift+F6 back): focus moves to the next landmark (`banner`, `navigation`, `main`,
    /// `complementary`, `form`, `search`, a labelled `region`) that owns a focusable entry, onto
    /// the control focused last inside it, else its [`crate::El::landmark_entry`] control, else
    /// its first owned Tab stop, skipping wrapper landmarks with no owned controls. Inside a modal
    /// it does nothing: the modal is the only pane.
    fn cycle_landmark(&mut self, app: &mut dyn AppDriver, back: bool, tx: &mut Tx) -> bool {
        if self.has_window_modal() || self.focused_modal_layer().is_some() { return false; }
        let order = self.tab_order();
        let marks: Vec<(usize, usize)> = (0..self.tree.nodes.len())
            .filter(|&i| is_landmark(&self.tree.nodes, i) && self.allowed(i) && node_sized(&self.tree.nodes, i) && !self.subtree_exiting(i))
            .filter_map(|i| {
                let first = order
                    .iter()
                    .copied()
                    .find(|&j| landmark_of(&self.tree.nodes, j) == Some(i))
                    .or_else(|| self.landmark_entry_in(i, &order))?;
                Some((i, first))
            })
            .collect();
        if marks.is_empty() { return false; }
        let here = self.focused_index().and_then(|f| marks.iter().rposition(|&(m, _)| path_inside(&self.tree.nodes, f, m)));
        let next = match here {
            Some(k) if back => (k + marks.len() - 1) % marks.len(),
            Some(k) => (k + 1) % marks.len(),
            None if back => marks.len() - 1,
            None => 0,
        };
        let (mark, first) = marks[next];
        let remembered = self
            .kbd
            .focus
            .scope_memory(&self.tree.nodes[mark].path)
            .and_then(|p| {
                self.live(p).filter(|&j| {
                    self.can_focus(j) && landmark_of(&self.tree.nodes, j) == Some(mark)
                })
            });
        let target = remembered
            .or_else(|| self.landmark_entry_in(mark, &order))
            .unwrap_or(first);
        self.focus_and_reveal(app, target, tx);
        true
    }

    /// `shown`: the focus highlight was visible before this key arrived.
    pub(in crate::runtime) fn focus_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, shown: bool, layer_scope: Option<usize>, tx: &mut Tx) -> bool {
        // WAI-ARIA Select-Only Combobox: Alt+Down opens a focused combobox popup.
        if ev.mods.alt && !(ev.mods.cmd || ev.mods.ctrl || ev.mods.logo || ev.mods.shift) && ev.key == Key::Down {
            let Some(i) = self.focused_index().filter(|&i| self.can_focus(i)) else { return false; };
            if self.tree.nodes[i].role() == "combobox" && self.tree.nodes[i].input.is_none() {
                if tx.key_repeat { tx.local_only = true; return true; }
                self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
                if let Some(f) = self.tree.nodes[i].handlers.on_press.clone() {
                    f(app.states(), tx);
                    if self.is_node_local_only(i) { tx.local_only = true; }
                } else {
                    tx.local_only = true;
                }
                return true;
            }
            return false;
        }
        // Windows/Linux-style menu bar activation: plain F10 or pure Alt+<char> access keys.
        if self.focus_menu_bar_key(app, ev, tx) {
            return true;
        }
        // With `Cx::option_tab`, Option-Tab (Shift-Option-Tab back) on macOS moves focus as Tab
        // does, through every control whatever the system's Keyboard navigation setting, as
        // Safari's does. Elsewhere Alt+Tab is the system's window switcher.
        let option_tab = (self.kbd.key_platform == crate::KeyPlatform::Mac) && self.commit.defaults.option_tab && ev.key == Key::Tab && ev.mods.alt && !(ev.mods.cmd || ev.mods.ctrl || ev.mods.logo);
        if (ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo) && !option_tab { return false; }
        // Activations (dismiss, press, open) fire once per press. Their repeats are consumed so
        // they reach nothing else; navigation below keeps repeating.
        let repeat = tx.key_repeat;
        if ev.key == Key::Escape && let Some(i) = self.escape_modal() {
            if repeat { tx.local_only = true; return true; }
            if let Some(f) = self.tree.nodes[i].handlers.modal.as_ref().and_then(|m| m.dismiss.clone()) {
                self.set_focus(app, None, self.kbd.focus.keyboard());
                f(app.states(), tx);
                if self.is_node_local_only(i) { tx.local_only = true; }
            } else {
                tx.local_only = true;
            }
            return true;
        }
        if ev.key == Key::Function(6) {
            if layer_scope.is_none() && self.cycle_landmark(app, ev.mods.shift, tx) {
                tx.local_only = true;
                return true;
            }
            return false;
        }
        if ev.key == Key::Tab {
            if self.focused_index().is_some_and(|i| self.edit.link_tab(&self.tree.nodes[i], ev.mods.shift)) {
                if let Some((dirty, cb_shared, cb_tx)) = self.notify_link_focus_change(app, None) {
                    if dirty { self.commit.dirty = true; }
                    if cb_shared { app.notify_state_changed(); }
                    merge(tx, cb_tx);
                }
                tx.local_only = true;
                return true;
            }
            let trap_modal = self.modal_tab_scope();
            let tab_ctx = crate::runtime::selectable::caret_browse::TabFilterCtx {
                trap_modal_path: trap_modal.map(|m| self.tree.nodes[m].path.to_string()),
                layer_scope_path: layer_scope.map(|l| self.tree.nodes[l].path.to_string()),
                option_tab,
            };
            if self.caret_row_tab(app, ev.mods.shift, &tab_ctx, tx) {
                tx.local_only = true;
                return true;
            }
            let order = self.filtered_tab_order(&tab_ctx);
            if order.is_empty() {
                if trap_modal.is_some() { tx.local_only = true; return true; }
                return false;
            }
            let current = order.iter().position(|&i| self.kbd.focus.is(&self.tree.nodes[i].path));
            // With nothing focused, Tab goes on from where focus was or the pointer pressed last;
            // from an element outside the Tab order (`tab_index(-1)`, a region a request focused),
            // it goes on from that element's place, as a browser's does.
            let from = self.kbd.focus.tab_start().filter(|_| self.commit.defaults.web_focus).and_then(|p| self.tree.find_path(p, |_| true))
                .or_else(|| self.focused_index().filter(|_| current.is_none()));
            let next = match (current, from) {
                (Some(i), _) if ev.mods.shift => (i + order.len() - 1) % order.len(),
                (Some(i), _) => (i + 1) % order.len(),
                (None, Some(k)) if ev.mods.shift => {
                    let key = tab_sort_key(&self.tree.nodes, k);
                    order.iter().rposition(|&j| tab_sort_key(&self.tree.nodes, j) < key).unwrap_or(order.len() - 1)
                }
                (None, Some(k)) => {
                    let key = tab_sort_key(&self.tree.nodes, k);
                    order.iter().position(|&j| tab_sort_key(&self.tree.nodes, j) > key).unwrap_or(0)
                }
                (None, None) if ev.mods.shift => order.len() - 1,
                (None, None) => 0,
            };
            let target = if self.commit.defaults.tab_into_view {
                self.tab_into_view(&order, next, current.map(|c| order[c]).or(from), ev.mods.shift, &tab_ctx)
            } else {
                order[next]
            };
            if let Some(host) = self.caret_row_stops_host_of(target)
                .filter(|&h| layer_scope.is_none_or(|l| path_inside(&self.tree.nodes, h, l)))
            {
                self.enter_caret_row_stops_host(app, host, ev.mods.shift, &tab_ctx, tx);
            } else {
                self.kbd
                    .native_view_focus
                    .set_next_entry_dir(crate::native_view::focus::FocusDir::from_back(ev.mods.shift));
                self.focus_and_reveal_links(app, target, ev.mods.shift, tx);
            }
            tx.local_only = true;
            return true;
        }
        let Some(i) = self.focused_index() else {
            if !ev.mods.shift
                && self.focused_input().is_none()
                && self.directional_focus_enter_unfocused(app, ev, layer_scope, tx)
            {
                tx.local_only = true;
                return true;
            }
            return false;
        };
        if !self.can_focus(i) { return false; }
        // Past Tab, a Shift-modified key navigates and presses nothing: it goes on to the app.
        // Typed text still type-selects (Shift-A is "A").
        if ev.mods.shift && !matches!(&ev.key, Key::Text(t) if !t.trim().is_empty()) { return false; }
        // A slider's keys come before its group's arrows. On a text field (a spin button),
        // Left and Right stay with the caret.
        if !self.node_disabled(i) && let Some(step) = self.tree.nodes[i].focus.step.clone() {
            // A right-to-left slider runs from its right: Left raises it.
            let rtl = self.tree.nodes[i].flow() == crate::el::Flow::Rtl;
            let field = self.tree.nodes[i].input.is_some();
            let delta = match ev.key {
                Key::Left if !field => Some(if rtl { 1 } else { -1 }),
                Key::Right if !field => Some(if rtl { -1 } else { 1 }),
                Key::Down => Some(-1), Key::Up => Some(1),
                Key::PageDown => Some(-10), Key::PageUp => Some(10),
                _ => None,
            };
            if let Some(delta) = delta {
                step(app.states(), delta, tx);
                if self.is_node_local_only(i) { tx.local_only = true; }
                return true;
            }
            if matches!(ev.key, Key::Home | Key::End) {
                let Some(f) = self.tree.nodes[i].focus.step_limit.clone() else { return false };
                f(app.states(), ev.key == Key::End, tx);
                if self.is_node_local_only(i) { tx.local_only = true; }
                return true;
            }
        }
        // A focused field inside a list row (an inline rename) keeps its letters and arrows.
        // When a focusable `focus_group` container holds focus itself, navigation and typeahead
        // enter its items directly (WAI-ARIA Menu and Listbox container focus).
        if self.tree.nodes[i].input.is_none()
            && !self.is_caret_browsing_node(&self.tree.nodes[i])
            && let Some(g) = self.focus_group(i).or_else(|| self.tree.nodes[i].focus.group.then_some(i))
                .filter(|&g| layer_scope.is_none_or(|l| self.node_inside_layer(g, l)))
        {
            let items: Vec<_> = (0..self.tree.nodes.len()).filter(|&j| self.can_focus(j) && self.focus_group(j) == Some(g)).collect();
            if !items.is_empty() {
                let vertical = VERTICAL_ROLES.contains(&self.tree.nodes[g].role());
                // A right-to-left row's first item is at its right: Left goes on to the next.
                let (back, ahead) = if self.tree.nodes[g].flow() == crate::el::Flow::Rtl { (Key::Right, Key::Left) } else { (Key::Left, Key::Right) };
                let backward = matches!(ev.key, Key::Up) || (!vertical && ev.key == back);
                let forward = matches!(ev.key, Key::Down) || (!vertical && ev.key == ahead);
                let pos = items.iter().position(|&j| j == i);
                let page = matches!(ev.key, Key::PageUp | Key::PageDown) && PAGED_ROLES.contains(&self.tree.nodes[g].role());
                let next = if backward || forward || page || matches!(ev.key, Key::Home | Key::End) {
                    self.kbd.type_select.reset();
                    Some(match (pos, &ev.key) {
                        (_, Key::Home) => 0,
                        (_, Key::End) => items.len() - 1,
                        (None, Key::PageUp) => 0,
                        (None, Key::PageDown) => items.len() - 1,
                        (None, _) if forward => 0,
                        (None, _) => items.len() - 1,
                        (Some(pos), Key::PageUp | Key::PageDown) => self.page_item(&items, pos, ev.key == Key::PageDown),
                        // A highlight the user cannot see yet appears where it is (a popup's checked
                        // item, else the first) before arrows move it; Up from nothing is the last.
                        (Some(pos), _) if self.tree.nodes[i].focus.highlight.is_some() && !shown =>
                            if backward && !self.tree.nodes[i].focus.selected { items.len() - 1 } else { pos },
                        (Some(pos), _) if CLAMPED_ROLES.contains(&self.tree.nodes[g].role()) =>
                            if backward { pos.saturating_sub(1) } else { (pos + 1).min(items.len() - 1) },
                        (Some(pos), _) if backward => (pos + items.len() - 1) % items.len(),
                        (Some(pos), _) => (pos + 1) % items.len(),
                    })
                } else if let Key::Text(t) = &ev.key && TYPE_SELECT_ROLES.contains(&self.tree.nodes[g].role()) && !t.trim().is_empty() {
                    let now = self.now_clock();
                    self.kbd.type_select(&self.tree.nodes, &items, pos, t, now)
                } else { None };
                if let Some(next) = next {
                    let target = items[next];
                    let action = self
                        .roving_follows(g, target)
                        .then(|| self.tree.nodes[target].handlers.on_press.clone())
                        .flatten();
                    self.focus_and_reveal(app, target, tx);
                    if let Some(f) = action {
                        f(app.states(), tx);
                        if self.is_node_local_only(target) { tx.local_only = true; }
                    } else {
                        tx.local_only = true;
                    }
                    return true;
                }
            }
        } else if self.tree.nodes[i].role() == "combobox" && self.tree.nodes[i].input.is_none() && matches!(ev.key, Key::Up | Key::Down) {
            // A popup button opens on its arrows as well as Space (NSPopUpButton).
            if repeat { tx.local_only = true; return true; }
            if let Some(f) = self.tree.nodes[i].handlers.on_press.clone() {
                f(app.states(), tx);
                if self.is_node_local_only(i) { tx.local_only = true; }
            } else {
                tx.local_only = true;
            }
            return true;
        }
        if self.tree.nodes[i].input.is_none()
            && !self.is_caret_browsing_node(&self.tree.nodes[i])
            && !self.scroller_owns_arrow(i, &ev.key)
            && self.directional_focus_key(app, ev, i, layer_scope, tx)
        {
            tx.local_only = true;
            return true;
        }
        // Space presses the focused control. Return presses only rows and links; for a button
        // it goes on to the default button (`default_button_key`, which ran first) or `on_key`.
        let space = ev.key == Key::Text(" ".into()) && !self.scrolls_on_space(i);
        if self.tree.nodes[i].input.is_none() && (space || (ev.key == Key::Enter && self.takes_return(i))) {
            // A row the user cannot see highlighted (the pointer left it) chooses nothing.
            if self.tree.nodes[i].focus.highlight.is_some() && !shown { self.kbd.focus.step(focus_machine::FocusEvent::Pointed); tx.local_only = true; return true; }
            if repeat { tx.local_only = true; return true; }
            if self.link_key(app, i, tx) {
                if self.is_node_local_only(i) { tx.local_only = true; }
                return true;
            }
            if let Some(f) = self.tree.nodes[i].handlers.on_press.clone() {
                f(app.states(), tx);
                if self.is_node_local_only(i) { tx.local_only = true; }
            } else {
                tx.local_only = true;
            }
            return true;
        }
        false
    }

    /// The item Page Down (or Up) moves to from `items[pos]`: the farthest one still inside a
    /// viewport's height of it, as a list's highlight pages in AppKit, at least one item on and
    /// stopping at the ends. Without a scroll view around it, the last (or first).
    fn page_item(&self, items: &[usize], pos: usize, down: bool) -> usize {
        let at = &self.tree.nodes[items[pos]];
        let page = std::iter::successors(at.parent(), |&p| self.tree.nodes[p].parent())
            .find(|&p| self.tree.nodes[p].scroll.is_some()).map_or(f32::INFINITY, |v| self.tree.nodes[v].local.h);
        let within = |j: &usize| {
            let n = &self.tree.nodes[items[*j]];
            if down { n.target[3] - at.target[1] <= page + 0.5 } else { at.target[3] - n.target[1] <= page + 0.5 }
        };
        let far = if down { (pos..items.len()).take_while(within).last() } else { (0..=pos).rev().take_while(within).last() };
        match far.filter(|&j| j != pos) {
            Some(j) => j,
            None if down => (pos + 1).min(items.len() - 1),
            None => pos.saturating_sub(1),
        }
    }
}

/// Whether `hay` starts with `prefix`, comparing lowercased on the fly: one candidate's
/// label costs no allocation (Unicode lowercases to any number of chars, as `str::to_lowercase`
/// and `char::to_lowercase` agree on).
pub(super) fn lower_starts_with(hay: &str, prefix: &str) -> bool {
    let mut want = prefix.chars().flat_map(char::to_lowercase);
    let mut next = want.next();
    for c in hay.chars().flat_map(char::to_lowercase) {
        match next {
            None => return true,
            Some(w) if c == w => next = want.next(),
            Some(_) => return false,
        }
    }
    next.is_none()
}

impl focus_machine::KeyboardState {
    /// Type-select: the typed prefix picks the first item whose label starts with it. A
    /// repeated letter cycles the items starting with it. The prefix resets after a pause.
    /// When `pos` is `None` (focus is on the group container itself), search starts at index 0.
    pub(in crate::runtime::input) fn type_select(&mut self, nodes: &[Node], items: &[usize], pos: Option<usize>, typed: &str, now: f64) -> Option<usize> {
        let buffer = self.type_select.typed(typed, now).to_owned();
        let first = buffer.chars().next()?;
        let cycle = buffer.chars().all(|c| c == first);
        let order = (0..items.len()).map(|k| match pos {
            Some(p) if cycle => (p + 1 + k) % items.len(),
            _ => k,
        });
        let mut one = [0u8; 4];
        let cycle_prefix: &str = first.encode_utf8(&mut one);
        let prefix: &str = if cycle { cycle_prefix } else { buffer.as_str() };
        order.into_iter().find(|&j| lower_starts_with(nodes[items[j]].label.as_deref().unwrap_or(""), prefix))
    }
}
