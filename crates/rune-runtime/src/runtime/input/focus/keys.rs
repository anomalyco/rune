//! Focus keys: default buttons, Tab, landmark cycling, group navigation and type-select.

use super::*;

#[doc(hidden)] pub mod space;
#[doc(hidden)] pub mod step_in;
#[doc(hidden)] pub mod tab;
#[doc(hidden)] pub use tab::FocusKeyOutcome;

impl RuntimeCore {
    /// The active key layer, if any: the last mounted, non-exiting, input-reachable node in tree
    /// order with `El::key_layer` or `El::key_layer_up`. Layers inside an `El::inert` subtree or
    /// behind an active modal are inactive.
    #[doc(hidden)] pub fn active_key_layer(&self) -> Option<usize> {
        let ok = |i: usize| self.allowed(i) && !self.subtree_exiting(i) && !self.subtree_unmounted(i);
        if let Some(indices) = self.tree.fresh_input_indices() {
            return indices.key_layers.iter().copied().filter(|&i| ok(i)).max_by(|&a, &b| cmp_preorder(&self.tree, a, b));
        }
        self.tree.walk_nodes_rev().find_map(|(i, n)| {
            (n.handlers
                .get()
                .is_some_and(|h| h.key_layer.is_some() || h.key_layer_up.is_some())
                && ok(i))
                .then_some(i)
        })
    }

    /// Whether node `i` is `layer` or inside it.
    #[inline]
    #[doc(hidden)] pub fn node_inside_layer(&self, i: usize, layer: usize) -> bool {
        path_inside(&self.tree, i, layer)
    }

    /// Whether the focused element (including a scrolled-out virtual input) is `layer` or inside it.
    #[doc(hidden)] pub fn focus_inside_layer(&self, layer: usize) -> bool {
        let Some(p) = self.kbd.focus.path() else { return false };
        let Some(node) = self.tree.get_node(layer) else { return false };
        let root = node.path.as_str();
        p == root || root.is_empty() || (p.len() > root.len() && p.starts_with(root) && p.as_bytes()[root.len()] == b'/')
    }

    #[inline]
    fn can_receive_element_keys(&self, i: usize) -> bool {
        self.can_focus(i)
            || (self.is_active_modal(i)
                && self.reachable(i)
                && !self.tree.node(i).focus.disabled
                && !ancestor_disabled_tree(&self.tree, i))
    }

    /// `El::on_key_preview` handlers on the focused element's allowed ancestors and the focused
    /// element itself, outermost first (DOM capture-phase `keydown` / WPF `PreviewKeyDown`).
    /// Runs for focused text fields too (including one scrolled out of a virtual list), stops at
    /// an active modal or inert boundary, and never runs on key-up.
    #[doc(hidden)] pub fn element_key_preview(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx, layer_scope: Option<usize>) -> bool {
        let i = match self.focused_index() {
            Some(i) if self.can_receive_element_keys(i) => i,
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
            None if self.active_virtual_focus().is_some() => {
                return self.virtual_element_key_preview(app, ev, tx, layer_scope);
            }
            _ => return false,
        };
        self.dispatch_element_keys(app, i, ev, tx, layer_scope, true)
    }

    /// `El::on_key` handlers on the focused element and its ancestors, innermost first. A
    /// focused text field's keys stay its own.
    #[doc(hidden)] pub fn element_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx, layer_scope: Option<usize>) -> bool {
        let Some(i) = self.focused_index() else {
            return self.virtual_element_key(app, ev, tx, layer_scope);
        };
        if !self.can_receive_element_keys(i) || self.focused_input().is_some() { return false; }
        let rtl = std::mem::replace(&mut tx.key_rtl, self.tree.node(i).flow() == crate::el::Flow::Rtl);
        let took = self.dispatch_element_keys(app, i, ev, tx, layer_scope, false);
        tx.key_rtl = rtl;
        took
    }

    #[inline]
    fn element_key_parent(&self, j: usize) -> Option<usize> {
        crate::runtime::commit::portal::portal_owner_index(&self.tree, j)
            .or_else(|| self.tree.get_node(j)?.parent())
            .filter(|&p| self.tree.is_alive(p))
    }

    /// Innermost active modal enclosing `start` (including `modal_exempt` descendants).
    pub(crate) fn active_modal_boundary(&self, start: usize) -> Option<usize> {
        self.kbd.modal_scope.as_ref()?;
        if let Some(m) = self.modal_containing(start) { return Some(m); }
        let len = self.tree.live_len();
        if !self.tree.is_alive(start) || !self.is_modal_exempt(start) { return None; }
        std::iter::successors(self.element_key_parent(start), |&j| self.element_key_parent(j))
            .take(len)
            .find_map(|j| self.modal_containing(j).or_else(|| self.is_active_modal(j).then_some(j)))
    }

    #[inline]
    pub(crate) fn in_modal_boundary(&self, modal: usize, j: usize) -> bool {
        self.modal_own_member(modal, j)
            || (self.is_modal_exempt(j) && self.active_modal_boundary(j) == Some(modal))
    }

    // Step through a portal root's logical owner so element key dispatch aligns with `key_layer`
    // and `focus_within`, stopping at modal (`allowed`/`in_modal_boundary`), exiting, or `layer_scope`.
    pub(super) fn dispatch_element_keys(&self, app: &mut dyn AppDriver, i: usize, ev: &KeyEvent, tx: &mut Tx, layer_scope: Option<usize>, preview: bool) -> bool {
        let len = self.tree.live_len();
        let modal = self.active_modal_boundary(i);
        let mut handlers: Vec<_> = std::iter::successors(Some(i).filter(|&k| self.tree.is_alive(k)), |&j| self.element_key_parent(j))
        .take(len)
        .take_while(|&j| {
            self.allowed(j)
                && !self.subtree_exiting(j)
                && modal.is_none_or(|m| self.in_modal_boundary(m, j))
                && layer_scope.is_none_or(|l| self.node_inside_layer(j, l))
        })
        .filter_map(|j| {
            let f = if preview { &self.tree.node(j).focus.key_preview } else { &self.tree.node(j).focus.key };
            Some((j, f.clone()?))
        })
        .collect();
        if preview { handlers.reverse(); }
        let can_target = self.focused_index() == Some(i)
            && (!preview || self.focused_input().is_none())
            && self.edit.focused_link_id(self.tree.node(i)).is_none();
        let prev_on_focused = tx.key_on_focused;
        let mut took = false;
        for (j, f) in handlers {
            tx.key_on_focused = can_target && j == i;
            if Tx::took(f(app.states(), ev, tx), tx) {
                if self.is_node_local_only(j) { tx.local_only = true; }
                took = true;
                break;
            } else if tx.cold().is_some_and(|c| c.defer_to_menu) { break; }
        }
        tx.key_on_focused = prev_on_focused;
        took
    }

    /// Runs `layer`'s `El::key_layer` handler, returning whether it consumed `ev`.
    #[doc(hidden)] pub fn run_key_layer(&mut self, app: &mut dyn AppDriver, layer: usize, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(f) = self.tree.node(layer).handlers.get().and_then(|h| h.key_layer.clone()) else { return false };
        let rtl = std::mem::replace(&mut tx.key_rtl, self.tree.node(layer).flow() == crate::el::Flow::Rtl);
        let prev_on_focused = std::mem::replace(
            &mut tx.key_on_focused,
            self.focused_index() == Some(layer)
                && self.focused_input().is_none()
                && self.edit.focused_link_id(self.tree.node(layer)).is_none(),
        );
        let took = Tx::took(f(app.states(), ev, tx), tx);
        tx.key_on_focused = prev_on_focused;
        tx.key_rtl = rtl;
        if took && self.is_node_local_only(layer) { tx.local_only = true; }
        took
    }

    /// Runs `layer`'s `El::key_layer_up` handler, logging and returning whether it consumed `ev`.
    #[doc(hidden)] pub fn take_key_layer_up(&mut self, app: &mut dyn AppDriver, layer: usize, ev: &KeyEvent, tx: &mut Tx, secure: bool) -> bool {
        let Some(f) = self.tree.node(layer).handlers.get().and_then(|h| h.key_layer_up.clone()) else { return false };
        let rtl = std::mem::replace(&mut tx.key_rtl, self.tree.node(layer).flow() == crate::el::Flow::Rtl);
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
    #[doc(hidden)] pub fn default_button_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, tx: &mut Tx, layer_scope: Option<usize>) -> bool {
        if self.kbd.focus.path().is_none() && self.focus_menu_bar_key(app, ev, tx) { return true; }
        if ev.key != Key::Enter || ev.mods != crate::Mods::default() { return false; }
        if self.focused_input().is_some() || self.focused_index().is_some_and(|i| self.takes_return(i)) || self.virtual_focus_takes_return() { return false; }
        self.press_default_button_in(app, tx, layer_scope)
    }

    /// Presses the default button, if one is in reach (and inside `layer_scope`, when set); a
    /// held Return presses it once.
    #[doc(hidden)] pub fn press_default_button_in(&mut self, app: &mut dyn AppDriver, tx: &mut Tx, layer_scope: Option<usize>) -> bool {
        let ok = |i: usize| self.reachable(i) && !self.node_press_disabled(i) && layer_scope.is_none_or(|l| self.node_inside_layer(i, l));
        let found = match self.tree.fresh_input_indices() {
            Some(indices) => indices.default_buttons.iter().copied().filter(|&i| ok(i)).max_by(|&a, &b| cmp_preorder(&self.tree, a, b)),
            None => self.tree.walk_nodes_rev().find_map(|(i, n)| {
                (n.focus.default && n.handlers.on_press.is_some() && ok(i)).then_some(i)
            }),
        };
        let Some(i) = found else { return false };
        if tx.key_repeat { tx.local_only = true; return true; }
        let f = self.tree.node(i).handlers.on_press.clone().unwrap();
        log_event!(self, "default {}", self.tree.node(i).path);
        f(app.states(), tx);
        if self.is_node_local_only(i) { tx.local_only = true; }
        true
    }

    /// Escape for the topmost open surface with `El::on_escape` (a popover) that an open modal
    /// allows (one inside it; one behind it is left to the modal's own Escape): mounted and not
    /// leaving, however far its entrance has come. True when one took it (a held Escape's
    /// repeats included, which do nothing more).
    #[doc(hidden)] pub fn escape_surface(&mut self, app: &mut dyn AppDriver, tx: &mut Tx, layer_scope: Option<usize>) -> bool {
        let ok = |i: usize| {
            self.allowed(i)
                && !self.subtree_exiting(i)
                && !self.subtree_unmounted(i)
                && layer_scope.is_none_or(|l| self.node_inside_layer(i, l))
        };
        let order = self.paint.layer_paint_order();
        let order_pos = |i: usize| -> usize {
            if order.is_empty() {
                0
            } else {
                order.iter().position(|&idx| idx as usize == i)
                    .or_else(|| self.tree.walk_nodes().position(|(j, _)| j == i))
                    .unwrap_or(0)
            }
        };
        let mut best: Option<(usize, i32, bool, Option<usize>)> = None;
        let mut consider = |i: usize| {
            if !ok(i) || self.tree.node(i).handlers.get().and_then(|h| h.on_escape.as_ref()).is_none() {
                return;
            }
            let explicit = crate::runtime::commit::portal::effective_escape_band(&self.tree, i);
            let rank = explicit.unwrap_or(crate::EscapeBand::DEFAULT).rank();
            match best {
                Some((bi, br, be, bpos)) if rank == br => {
                    let bp = bpos.unwrap_or_else(|| order_pos(bi));
                    let pos = order_pos(i);
                    let beats = pos.cmp(&bp).then_with(|| cmp_preorder(&self.tree, i, bi)).is_gt();
                    best = Some(if beats { (i, rank, explicit.is_some(), Some(pos)) } else { (bi, br, be, Some(bp)) });
                }
                Some((_, br, _, _)) if rank < br => {}
                _ => best = Some((i, rank, explicit.is_some(), None)),
            }
        };
        match self.tree.fresh_input_indices() {
            Some(indices) => {
                for &i in &indices.escape_nodes {
                    consider(i);
                }
            }
            None => {
                for (i, _) in self.tree.walk_nodes() {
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
        let Some(f) = self.tree.node(i).handlers.get().and_then(|h| h.on_escape.clone()) else {
            return false;
        };
        if tx.key_repeat { tx.local_only = true; return true; }
        log_event!(self, "escape {}", self.tree.node(i).path);
        f(app.states(), tx);
        if self.is_node_local_only(i) { tx.local_only = true; }
        true
    }

    /// Whether `cb_tx` asks to scroll (or halt) any ancestor scroll viewport of `target`.
    pub(crate) fn scroll_overrides_target(&self, cb_tx: &Tx, target: usize) -> bool {
        let Some(cold) = cb_tx.cold() else { return false };
        if !cold.scrolls() { return false; }
        let hits_ancestor_viewport = |selector: &str| {
            let mut up = self.tree.parent_of(target);
            while let Some(s) = up {
                if self.tree.node(s).scroll.is_some() && self.tree.node(s).named(selector) {
                    return true;
                }
                up = self.tree.parent_of(s);
            }
            self.tree.walk_present()
                .find(|&i| self.tree.node(i).named(selector) && !self.subtree_exiting(i))
                .and_then(|i| {
                    std::iter::successors(Some(i), |&p| self.tree.parent_of(p))
                        .find(|&p| self.tree.node(p).scroll.is_some())
                })
                .is_some_and(|v| path_inside(&self.tree, target, v))
        };
        let reveal_hits_ancestor = |r: &crate::runtime::ScrollReveal| {
            if let Some(scope) = r.scope.as_deref()
                && !std::iter::successors(Some(target), |&p| self.tree.parent_of(p))
                    .any(|p| self.tree.node(p).named(scope))
            {
                return false;
            }
            if let Some(i) = self.tree.walk_present()
                .find(|&i| self.tree.node(i).named(&r.key) && !self.subtree_exiting(i))
            {
                return std::iter::successors(Some(i), |&p| self.tree.parent_of(p))
                    .find(|&p| self.tree.node(p).scroll.is_some())
                    .is_some_and(|v| path_inside(&self.tree, target, v));
            }
            // Unmounted virtual row key: treat as targeting `target`'s viewport (already
            // narrowed by `r.scope` above when specified).
            std::iter::successors(self.tree.parent_of(target), |&p| self.tree.parent_of(p))
                .any(|p| self.tree.node(p).scroll.is_some())
        };
        cold.scroll_offsets.iter().any(|r| hits_ancestor_viewport(&r.key))
            || cold.scroll_flings.iter().any(|(k, ..)| hits_ancestor_viewport(k))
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
    #[doc(hidden)] pub fn focus_and_reveal(&mut self, app: &mut dyn AppDriver, target: usize, tx: &mut Tx) {
        self.focus_and_reveal_inner(app, target, true, link_focus::LinkFocusEntry::None, tx);
    }

    #[cfg_attr(not(any(feature = "text-selection", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn focus_and_reveal_ring(&mut self, app: &mut dyn AppDriver, target: usize, ring: bool, tx: &mut Tx) {
        self.focus_and_reveal_inner(app, target, ring, link_focus::LinkFocusEntry::None, tx);
    }

    /// Like [`Self::focus_and_reveal`], entering `target`'s inline links from the start
    /// (`backward == false`) or end (`backward == true`) before focus callbacks run.
    #[doc(hidden)] pub fn focus_and_reveal_links(&mut self, app: &mut dyn AppDriver, target: usize, backward: bool, tx: &mut Tx) {
        self.focus_and_reveal_inner(app, target, true, link_focus::LinkFocusEntry::Enter { backward }, tx);
    }

    #[cfg_attr(not(any(feature = "text-selection", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn focus_and_reveal_links_ring(&mut self, app: &mut dyn AppDriver, target: usize, backward: bool, ring: bool, tx: &mut Tx) {
        self.focus_and_reveal_inner(app, target, ring, link_focus::LinkFocusEntry::Enter { backward }, tx);
    }

    #[doc(hidden)] pub fn focus_and_reveal_inner(&mut self, app: &mut dyn AppDriver, target: usize, ring: bool, link_entry: link_focus::LinkFocusEntry, tx: &mut Tx) -> (bool, bool) {
        let path = self.tree.node(target).path.clone();
        let key = self.tree.node(target).key.clone();
        let reveal_caret = self.tree.node(target).input.as_ref().is_some_and(|i| i.reveal_caret_on_focus);
        let (changed, cb_changed, cb_tx) = self.set_focus_collecting_with_links(app, Some(path.to_string()), ring, true, link_entry);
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
                    Some(focus_machine::FocusRequest::Blur | focus_machine::FocusRequest::StepIn { .. }) => true,
                    Some(focus_machine::FocusRequest::Focus(scope, to, _, ask)) => {
                        let out_of_scope = scope.as_deref().is_some_and(|s| {
                            s.is_empty() || !self.tree.get_node(target).and_then(|n| n.parent()).is_some_and(|p| super::focus_scope_matches(&self.tree.node(p).path, s, *ask))
                        });
                        out_of_scope || (to != &path && key.as_deref() != Some(to.as_str()))
                    }
                    None => false,
                };
            let scrolled_viewport = self.scroll_overrides_target(&cb_tx, target);
            if !reveal_caret && !redirected && !scrolled_viewport {
                tx.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::for_focus(None, path.to_string()));
            }
            merge(tx, cb_tx);
        } else if !reveal_caret {
            tx.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::for_focus(None, path.to_string()));
        }
        (changed, cb_changed)
    }

    /// Preferred initial focus target inside landmark `mark` when F6 enters it with no live
    /// remembered control: the first Tab stop owned by `mark` marked with
    /// [`crate::El::landmark_entry`] (or belonging to a [`crate::El::focus_group`] marked with it),
    /// else the first focusable descendant owned by `mark` marked with it. Descendants inside a
    /// nested landmark belong to that inner landmark and do not claim `mark`.
    fn landmark_entry_in(&self, mark: usize, order: &[usize]) -> Option<usize> {
        let in_mark = |j: usize| landmark_of(&self.tree, j) == Some(mark);
        order
            .iter()
            .copied()
            .find(|&j| {
                in_mark(j)
                    && (self.tree.node(j).focus.landmark_entry
                        || self
                            .focus_group(j)
                            .is_some_and(|g| self.tree.node(g).focus.landmark_entry && in_mark(g)))
            })
            .or_else(|| {
                self.tree
                    .walk_present()
                    .find(|&j| self.tree.node(j).focus.landmark_entry && self.can_focus(j) && in_mark(j))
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
        let marks: Vec<(usize, usize)> = self.tree
            .walk_present()
            .filter(|&i| is_landmark(&self.tree, i) && self.allowed(i) && node_sized_tree(&self.tree, self.geom(), i) && !self.subtree_exiting(i))
            .filter_map(|i| {
                let first = order
                    .iter()
                    .copied()
                    .find(|&j| landmark_of(&self.tree, j) == Some(i))
                    .or_else(|| self.landmark_entry_in(i, &order))?;
                Some((i, first))
            })
            .collect();
        if marks.is_empty() { return false; }
        let here = self.focused_index().and_then(|f| marks.iter().rposition(|&(m, _)| path_inside(&self.tree, f, m)));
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
            .scope_memory(&self.tree.node(mark).path)
            .and_then(|p| {
                self.live(p).filter(|&j| {
                    self.can_focus(j) && landmark_of(&self.tree, j) == Some(mark)
                })
            });
        let target = remembered
            .or_else(|| self.landmark_entry_in(mark, &order))
            .unwrap_or(first);
        self.focus_and_reveal(app, target, tx);
        true
    }

    /// `shown`: the focus highlight was visible before this key arrived.
    #[doc(hidden)] pub fn focus_key(&mut self, app: &mut dyn AppDriver, ev: &KeyEvent, shown: bool, layer_scope: Option<usize>, physical_key: Option<crate::PhysicalKeyCode>, tx: &mut Tx) -> FocusKeyOutcome {
        use FocusKeyOutcome::{Handled, Ignored, Local};
        if tx.key_modifier_state.hyper() || tx.key_modifier_state.xkb_meta() {
            return Ignored;
        }
        // WAI-ARIA Select-Only Combobox: Alt+Down opens a focused combobox popup.
        if ev.mods.alt && !(ev.mods.cmd || ev.mods.ctrl || ev.mods.logo || ev.mods.shift) && ev.key == Key::Down {
            let Some(i) = self.focused_index().filter(|&i| self.can_focus(i)) else {
                return self.virtual_focus_alt_down(app, physical_key, tx);
            };
            if self.tree.node(i).role() == "combobox" && self.tree.node(i).input.is_none() {
                if tx.key_repeat { tx.local_only = true; return Local; }
                if !self.node_press_disabled(i)
                    && let Some(f) = self.tree.node(i).handlers.on_press.clone()
                {
                    self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
                    tx.with_physical_key(physical_key, |tx| f(app.states(), tx));
                    if self.is_node_local_only(i) { tx.local_only = true; }
                    return Handled;
                }
                self.kbd.pending_nav_key = false; tx.local_only = true;
                return Local;
            }
            return Ignored;
        }
        // Windows/Linux-style menu bar activation: plain F10 or pure Alt+<char> access keys.
        if tx.with_physical_key(physical_key, |tx| self.focus_menu_bar_key(app, ev, tx)) {
            return Handled;
        }
        // With `Cx::option_tab`, Option-Tab (Shift-Option-Tab back) on macOS moves focus as Tab
        // does, through every control whatever the system's Keyboard navigation setting, as
        // Safari's does. Elsewhere Alt+Tab is the system's window switcher.
        let option_tab = (self.kbd.key_platform == crate::KeyPlatform::Mac) && self.commit.defaults.option_tab && ev.key == Key::Tab && ev.mods.alt && !(ev.mods.cmd || ev.mods.ctrl || ev.mods.logo);
        if (ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo) && !option_tab { return Ignored; }
        // Activations (dismiss, press, open) fire once per press. Their repeats are consumed so
        // they reach nothing else; navigation below keeps repeating.
        let repeat = tx.key_repeat;
        if ev.key == Key::Escape && let Some(i) = self.escape_modal() {
            if repeat { tx.local_only = true; return Local; }
            if let Some(f) = self.tree.node(i).handlers.modal.as_ref().and_then(|m| m.dismiss.clone()) {
                self.set_focus(app, None, self.kbd.focus.keyboard());
                f(app.states(), tx);
                if self.is_node_local_only(i) { tx.local_only = true; }
                return Handled;
            }
            tx.local_only = true;
            return Local;
        }
        if ev.key == Key::Function(6) {
            if layer_scope.is_none() && self.cycle_landmark(app, ev.mods.shift, tx) {
                tx.local_only = true;
                return Local;
            }
            return Ignored;
        }
        if ev.key == Key::Tab {
            return self.handle_tab_key(app, ev.mods.shift, option_tab, layer_scope, tx);
        }
        let Some(i) = self.focused_index() else {
            let outcome = self.virtual_focus_key(app, ev, shown, layer_scope, physical_key, tx);
            if outcome != Ignored { return outcome; }
            if !ev.mods.shift
                && self.focused_input().is_none()
                && self.active_virtual_focus().is_none()
                && self.directional_focus_enter_unfocused(app, ev, layer_scope, tx)
            {
                tx.local_only = true;
                return Local;
            }
            return Ignored;
        };
        if !self.can_focus(i) { return Ignored; }
        // Past Tab, a Shift-modified key navigates and presses nothing: it goes on to the app.
        // Typed text still type-selects (Shift-A is "A").
        if ev.mods.shift && !matches!(&ev.key, Key::Text(t) if !t.trim().is_empty()) { return Ignored; }
        // A slider's keys come before its group's arrows. On a text field (a spin button),
        // Left and Right stay with the caret.
        if !self.node_disabled(i) && let Some(step) = self.tree.node(i).focus.step.clone() {
            // A right-to-left slider runs from its right: Left raises it.
            let rtl = self.tree.node(i).flow() == crate::el::Flow::Rtl;
            let field = self.tree.node(i).input.is_some();
            let delta = match ev.key {
                Key::Left if !field => Some(if rtl { 1 } else { -1 }),
                Key::Right if !field => Some(if rtl { -1 } else { 1 }),
                Key::Down => Some(-1), Key::Up => Some(1),
                Key::PageDown => Some(-10), Key::PageUp => Some(10),
                _ => None,
            };
            if let Some(delta) = delta {
                self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
                step(app.states(), delta, tx);
                if self.is_node_local_only(i) { tx.local_only = true; }
                return Handled;
            }
            if matches!(ev.key, Key::Home | Key::End) {
                let Some(f) = self.tree.node(i).focus.step_limit.clone() else { return Ignored };
                self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
                f(app.states(), ev.key == Key::End, tx);
                if self.is_node_local_only(i) { tx.local_only = true; }
                return Handled;
            }
        }
        // A focused field inside a list row (an inline rename) keeps its letters and arrows.
        // When a focusable `focus_group` container holds focus itself, navigation and typeahead
        // enter its items directly (WAI-ARIA Menu and Listbox container focus).
        if self.tree.node(i).input.is_none()
            && !self.is_caret_browsing_node(self.tree.node(i))
            && let Some(g) = self.focus_group(i).or_else(|| self.tree.node(i).focus.group.then_some(i))
                .filter(|&g| layer_scope.is_none_or(|l| self.node_inside_layer(g, l)))
        {
            let items = self.focus_group_items(g);
            if let Some(outcome) = self.virtual_focus_group_key(app, ev, shown, i, g, &items, physical_key, tx) {
                if outcome != Ignored {
                    let cur_is_input = self.focused_index().is_some_and(|fi| self.tree.node(fi).input.is_some());
                    return if outcome == Local && cur_is_input { Handled } else { outcome };
                }
            } else if !items.is_empty() {
                let (backward, forward) = focus_group_arrow_dir(self.tree.node(g), &ev.key);
                let clamped = focus_group_clamped(self.tree.node(g));
                let wrap_disabled = self.tree.node(g).focus.group_wrap == Some(false);
                let pos = items.iter().position(|&j| j == i);
                let page = matches!(ev.key, Key::PageUp | Key::PageDown) && PAGED_ROLES.contains(&self.tree.node(g).role());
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
                        // item, else the first) before arrows move it; Up from nothing is the last
                        // unless wrapping is explicitly disabled.
                        (Some(pos), _) if self.tree.node(i).focus.highlight.is_some() && !shown =>
                            if backward && !self.tree.node(i).focus.selected && !wrap_disabled { items.len() - 1 } else { pos },
                        (Some(pos), _) if clamped =>
                            if backward { pos.saturating_sub(1) } else { (pos + 1).min(items.len() - 1) },
                        (Some(pos), _) if backward => (pos + items.len() - 1) % items.len(),
                        (Some(pos), _) => (pos + 1) % items.len(),
                    })
                } else if let Key::Text(t) = &ev.key && TYPE_SELECT_ROLES.contains(&self.tree.node(g).role()) && (!t.trim().is_empty() || (t == " " && self.kbd.type_select.is_active(self.now_clock()))) {
                    let now = self.now_clock();
                    let hit = self.kbd.type_select(&self.tree, &items, pos, t, now);
                    if hit.is_none() && t == " " { tx.local_only = true; return Local; }
                    hit
                } else { None };
                if let Some(next) = next {
                    let target = items[next];
                    let moved = target != i;
                    let move_info = (moved && self.tree.node(g).focus.on_group_move.is_some()).then(|| {
                        self.virtual_focus_group_move_in_group(g, &items, target)
                            .unwrap_or_else(|| crate::FocusGroupMove::from_parts(next, self.tree.node(target).key.as_deref().map(str::to_owned)))
                    });
                    self.focus_and_reveal(app, target, tx);
                    if self.run_focus_group_callbacks(app, g, target, moved, move_info, physical_key, tx) {
                        return Handled;
                    }
                    return Local;
                }
            }
        } else if self.tree.node(i).role() == "combobox" && self.tree.node(i).input.is_none() && matches!(ev.key, Key::Up | Key::Down) {
            // A popup button opens on its arrows as well as Space (NSPopUpButton).
            if repeat { tx.local_only = true; return Local; }
            if !self.node_press_disabled(i)
                && let Some(f) = self.tree.node(i).handlers.on_press.clone()
            {
                self.kbd.focus.step(focus_machine::FocusEvent::Navigated);
                tx.with_physical_key(physical_key, |tx| f(app.states(), tx));
                if self.is_node_local_only(i) { tx.local_only = true; }
                return Handled;
            }
            self.kbd.pending_nav_key = false; tx.local_only = true;
            return Local;
        }
        if self.tree.node(i).input.is_none()
            && !self.is_caret_browsing_node(self.tree.node(i))
            && !self.scroller_owns_arrow(i, &ev.key)
            && self.directional_focus_key(app, ev, i, layer_scope, tx)
        {
            tx.local_only = true;
            return Local;
        }
        // Space presses the focused control. Return presses only rows and links; for a button
        // it goes on to the default button (`default_button_key`, which ran first) or `on_key`.
        let space = ev.key == Key::Text(" ".into()) && !self.scrolls_on_space(i);
        if self.tree.node(i).input.is_none() && (space || (ev.key == Key::Enter && self.takes_return(i))) {
            // A row the user cannot see highlighted (the pointer left it) chooses nothing.
            if self.tree.node(i).focus.highlight.is_some() && !shown { self.kbd.focus.step(focus_machine::FocusEvent::Pointed); tx.local_only = true; return Local; }
            if repeat { tx.local_only = true; return Local; }
            if let Some(outcome) = self.try_arm_activation_key(app, i, space, tx) {
                return outcome;
            }
            if tx.with_physical_key(physical_key, |tx| self.link_key(app, i, tx)) {
                if self.is_node_local_only(i) { tx.local_only = true; }
                return Handled;
            }
            if !self.node_press_disabled(i)
                && let Some(f) = self.tree.node(i).handlers.on_press.clone()
            {
                tx.with_physical_key(physical_key, |tx| f(app.states(), tx));
                if self.is_node_local_only(i) { tx.local_only = true; }
                return Handled;
            }
            tx.local_only = true;
            return Local;
        }
        Ignored
    }
    /// The item Page Down (or Up) moves to from `items[pos]`: the farthest one still inside a
    /// viewport's height of it, as a list's highlight pages in AppKit, at least one item on and
    /// stopping at the ends. Without a scroll view around it, the last (or first).
    #[doc(hidden)] pub fn page_item(&self, items: &[usize], pos: usize, down: bool) -> usize {
        let at = self.tree.node(items[pos]);
        let at_t = self.node_target(items[pos]);
        let page = std::iter::successors(at.parent(), |&p| self.tree.node(p).parent())
            .find(|&p| self.tree.node(p).scroll.is_some()).map_or(f32::INFINITY, |v| self.node_h(self.tree.node(v)));
        let within = |j: &usize| {
            let nt = self.node_target(items[*j]);
            if down { nt[3] - at_t[1] <= page + 0.5 } else { at_t[3] - nt[1] <= page + 0.5 }
        };
        let far = if down { (pos..items.len()).take_while(within).last() } else { (0..=pos).rev().take_while(within).last() };
        match far.filter(|&j| j != pos) {
            Some(j) => j,
            None if down => (pos + 1).min(items.len() - 1),
            None => pos.saturating_sub(1),
        }
    }

    /// Runs `focus_follows` (`on_press` on `target`, when not press-disabled) and
    /// `El::on_focus_group_move` on group `g` after roving focus lands on `target`. Returns
    /// `true` when at least one callback ran (honoring `tx.live_only()` and `tx.local_only()`),
    /// or `false` for a pure-local focus update.
    #[doc(hidden)] pub fn run_focus_group_callbacks(
        &mut self,
        app: &mut dyn AppDriver,
        g: usize,
        target: usize,
        moved: bool,
        move_info: Option<crate::FocusGroupMove>,
        physical_key: Option<crate::PhysicalKeyCode>,
        tx: &mut Tx,
    ) -> bool {
        let action = (self.roving_follows(g, target) && !self.node_press_disabled(target))
            .then(|| self.tree.node(target).handlers.on_press.clone())
            .flatten();
        let on_move = if moved {
            self.tree.node(g).focus.on_group_move.clone()
        } else {
            None
        };
        let mut ran_any = false;
        if let Some(f) = action {
            tx.with_physical_key(physical_key, |tx| f(app.states(), tx));
            if self.is_node_local_only(target) {
                tx.local_only = true;
            }
            ran_any = true;
        }
        if let Some(f) = on_move
            && let Some(mv) = move_info
        {
            if ran_any {
                let flags = crate::el::take_chain_flags(tx);
                f(app.states(), mv, tx);
                if self.is_node_local_only(g) {
                    tx.local_only = true;
                }
                crate::el::merge_chain_flags(tx, flags);
            } else {
                f(app.states(), mv, tx);
                if self.is_node_local_only(g) {
                    tx.local_only = true;
                }
            }
            ran_any = true;
        }
        if !ran_any {
            tx.local_only = true;
        }
        ran_any
    }
}

/// Resolves arrow-key direction `(backward, forward)` for roving focus group `group`, honoring
/// `FocusGroupAxis` (preserving `VERTICAL_ROLES` for `Auto`) and `Flow::Rtl` horizontal mirroring.
#[doc(hidden)] pub fn focus_group_arrow_dir(group: &Node, key: &Key) -> (bool, bool) {
    // A right-to-left row's first item is at its right: Left goes on to the next.
    let (back, ahead) = if group.flow() == crate::el::Flow::Rtl {
        (Key::Right, Key::Left)
    } else {
        (Key::Left, Key::Right)
    };
    let (use_vertical, use_horizontal) = match group.focus.group_axis {
        crate::FocusGroupAxis::Auto => (true, !VERTICAL_ROLES.contains(&group.role())),
        crate::FocusGroupAxis::Horizontal => (false, true),
        crate::FocusGroupAxis::Vertical => (true, false),
        crate::FocusGroupAxis::Both => (true, true),
    };
    let backward = (use_vertical && *key == Key::Up) || (use_horizontal && *key == back);
    let forward = (use_vertical && *key == Key::Down) || (use_horizontal && *key == ahead);
    (backward, forward)
}

/// Whether roving focus group `group` clamps at its ends instead of wrapping around.
#[inline]
#[doc(hidden)] pub fn focus_group_clamped(group: &Node) -> bool {
    match group.focus.group_wrap {
        Some(wrap) => !wrap,
        None => CLAMPED_ROLES.contains(&group.role()),
    }
}

/// Whether `hay` starts with `prefix`, comparing lowercased on the fly: one candidate's
/// label costs no allocation (Unicode lowercases to any number of chars, as `str::to_lowercase`
/// and `char::to_lowercase` agree on).
#[doc(hidden)] pub fn lower_starts_with(hay: &str, prefix: &str) -> bool {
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
    #[doc(hidden)] pub fn type_select(&mut self, tree: &types::TreeState, items: &[usize], pos: Option<usize>, typed: &str, now: f64) -> Option<usize> {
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
        order.into_iter().find(|&j| lower_starts_with(tree.node(items[j]).label.as_deref().unwrap_or(""), prefix))
    }
}
