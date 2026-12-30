use super::*;
#[doc(hidden)] pub use rune_el::runtime::toolbar::OnPress;

impl RuntimeCore {
    /// What a press on node `i` leaves as it is, from it and its ancestors.
    fn on_press_keeps(&self, i: usize) -> OnPress {
        std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .take_while(|&p| self.allowed(p))
            .map(|p| self.tree.node(p).focus.preserve_on_press)
            .fold(OnPress::default(), |a, b| OnPress { focus: a.focus || b.focus, selection: a.selection || b.selection })
    }

    /// A press on node `i` keeps the text selection (and so the focus too).
    #[doc(hidden)] pub fn press_keeps_selection(&self, i: usize) -> bool {
        self.on_press_keeps(i).selection
    }

    /// A press on node `i` leaves the focused field focused.
    #[doc(hidden)] pub fn press_keeps_focus(&self, i: usize) -> bool {
        let keeps = self.on_press_keeps(i);
        keeps.focus || keeps.selection
    }

    /// Whether a double-click's word on node `i` widens over trailing spaces and tabs on Windows,
    /// from the nearest [`El::trailing_space_on_double_click`] on `i` or its ancestors (`true`
    /// when unset).
    #[doc(hidden)] pub fn trailing_space_on_double_click_for(&self, i: usize) -> bool {
        std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .find_map(|p| self.tree.node(p).cold.trailing_space_on_double_click)
            .unwrap_or(true)
    }

    /// First selectable text of the list item whose non-selectable marker covers `(x, y)`,
    /// if no selectable text or overlying hit target sits above it. Works in both LTR and RTL
    /// lists and nested lists because it checks the marker node's own drawn box.
    #[doc(hidden)] pub fn marker_anchor_at(&self, x: f32, y: f32) -> Option<usize> {
        use std::ops::ControlFlow;
        let root = self.top_hit(x, y).or_else(|| self.tree.root_slot())?;
        crate::runtime::selectable::virtual_selection::order::for_each_rev_preorder(&self.tree, root, |li| {
            let n = self.tree.node(li);
            let in_list = || {
                std::iter::successors(n.parent(), |&p| self.tree.parent_of(p))
                    .find(|&p| {
                        let r = self.tree.node(p).role();
                        !matches!(r, "" | "none" | "presentation")
                            && !(r == "group" && !self.tree.node(p).explicit_group())
                    })
                    .is_some_and(|p| self.tree.node(p).role() == "list")
            };
            let is_item = n.role() == "listitem"
                || (n.role() == "checkbox" && !n.has_primary_handler() && in_list());
            if !is_item || !self.allowed(li) || self.subtree_exiting(li) {
                return ControlFlow::Continue(());
            }
            let Some(marker) = self.tree.first_child(li) else {
                return ControlFlow::Continue(());
            };
            let mn = self.tree.node(marker);
            if !(mn.a11y.hidden || mn.role() == "list-marker")
                || !self.allowed(marker)
                || self.subtree_exiting(marker)
                || self.paint.drawn.get(marker).is_none_or(|d| d[2] <= 0.0 || d[3] <= 0.0)
                || !self.node_contains(marker, x, y)
            {
                return ControlFlow::Continue(());
            }
            let mut cur = self.tree.walk_preorder_skip(li);
            cur.next();
            while let Some(j) = cur.next() {
                if j == marker {
                    cur.skip_subtree(marker);
                    continue;
                }
                if self.is_selectable(j) && self.allowed(j) && !self.subtree_exiting(j) {
                    return ControlFlow::Break(j);
                }
            }
            ControlFlow::Continue(())
        })
    }

    /// A primary press on `target` (None: on nothing). On selectable text it starts a selection
    /// (one click places it — or arms waiting for drag slop on an inline link or an element with
    /// `El::click_slop` — two select a word, three a paragraph, and Shift extends the current one
    /// into another text of its group). Anywhere else it clears the selection.
    #[doc(hidden)] pub fn selection_down(&mut self, target: Option<usize>, x: f32, y: f32, touch: bool, wait_slop: bool) {
        self.selection_down_with_primary(target, None, x, y, touch, wait_slop);
    }

    fn selection_down_with_primary(&mut self, target: Option<usize>, primary: Option<usize>, x: f32, y: f32, touch: bool, wait_slop: bool) {
        use super::selectable::{Unit, phase, virtual_selection::EndRef, with_trailing_space};
        let Some(i) = target.filter(|&i| self.is_selectable(i)) else {
            self.clear_text_selection();
            self.edit.selectable.presses.clear();
            return;
        };
        self.ensure_text_layout(i);
        let on_link = self.link_at(i, x, y).is_some();
        let Some(at) = self.text_index_at(i, x, y) else { return };
        let path = self.tree.node(i).path.clone();
        let content = self.content_of(i).to_owned();
        let now = self.input_clock();
        let clicks = self.edit.selectable.presses.press(&path, now, (x, y), self.double_click_interval, touch).min(3);
        if !touch
            && clicks == 1
            && self.try_arm_selectable_text_drag(i, primary, (x, y), on_link, wait_slop)
        {
            return;
        }
        let i_end = EndRef::Mounted(i);
        let holder = self.selection_holder_end().filter(|&h| h == i_end || self.end_same_group(h, i_end));
        match holder {
            // Keep the anchor; the focus follows the pointer from here.
            Some(h) if clicks == 1 && self.edit.selectable.shift => {
                self.select_step(phase::Event::Extend { focus: at, far: (h != i_end).then(|| phase::Far::new(path.to_string(), content)) });
            }
            // A first press on an inline link or an element with `El::click_slop` stays armed
            // until pointer motion crosses its drag slop, so trembling clicks still activate while
            // drags start text selection from the original press point.
            _ if clicks == 1 && (on_link || wait_slop) => {
                self.select_step(phase::Event::Arm { path: path.to_string(), content, at, arm: phase::Arm::HeldSlop });
            }
            _ => {
                let unit = match clicks { 1 => Unit::Char, 2 => Unit::Word, _ => Unit::Paragraph };
                let origin = self.unit_in(i, at, unit);
                let origin = if unit == Unit::Word && self.trailing_space_on_double_click_for(i) {
                    with_trailing_space(&content, origin)
                } else {
                    origin
                };
                self.select_step(phase::Event::Press { path: path.to_string(), content, unit, origin });
                if touch && clicks >= 2 {
                    self.edit.bump_touch_selection_rev();
                }
            }
        }
    }

    /// Primary press on a list item's non-selectable marker: single click arms a drag anchored at
    /// byte 0 of `i` without selecting or moving any caret; Shift+click extends to byte 0; double-
    /// and triple-click select the first word or paragraph of `i` (never the marker itself).
    fn selection_down_marker(&mut self, i: usize, x: f32, y: f32, touch: bool) {
        use super::selectable::{Unit, phase, virtual_selection::EndRef, with_trailing_space};
        let path = self.tree.node(i).path.clone();
        let content = self.content_of(i).to_owned();
        let now = self.input_clock();
        let clicks = self.edit.selectable.presses.press(&path, now, (x, y), self.double_click_interval, touch).min(3);
        let i_end = EndRef::Mounted(i);
        let holder = self.selection_holder_end().filter(|&h| h == i_end || self.end_same_group(h, i_end));
        match holder {
            Some(h) if clicks == 1 && self.edit.selectable.shift => {
                self.select_step(phase::Event::Extend {
                    focus: 0,
                    far: (h != i_end).then(|| phase::Far::new(path.to_string(), content)),
                });
            }
            _ if clicks == 1 => {
                self.select_step(phase::Event::Arm { path: path.to_string(), content, at: 0, arm: phase::Arm::Marker });
            }
            _ => {
                let unit = if clicks == 2 { Unit::Word } else { Unit::Paragraph };
                let origin = self.unit_in(i, 0, unit);
                let origin = if unit == Unit::Word && self.trailing_space_on_double_click_for(i) {
                    with_trailing_space(&content, origin)
                } else {
                    origin
                };
                self.select_step(phase::Event::Press { path: path.to_string(), content, unit, origin });
                if touch && clicks >= 2 {
                    self.edit.bump_touch_selection_rev();
                }
            }
        }
    }

    /// Whether node `i` is drawn, allowed, visible, and covers window point `(x, y)` inside its
    /// clips and transforms.
    fn node_visible_at(&self, i: usize, x: f32, y: f32) -> bool {
        self.allowed(i)
            && !self.subtree_exiting(i)
            && self.paint.drawn.get(i).is_some_and(|d| d[2] > 0.0 && d[3] > 0.0)
            && self.paint.inh_scratch.get(i).is_none_or(|h| !h.anchor_hidden() && h.opacity > 0.001)
            && self.node_contains(i, x, y)
    }

    /// Whether a visible descendant of `off_node` covering `(x, y)` re-enabled text selection
    /// (`El::selection_enabled(true)` inside `El::selection_enabled(false)`).
    fn selection_re_enabled_at(&self, off_node: usize, x: f32, y: f32) -> bool {
        self.tree
            .walk_preorder(off_node)
            .skip(1)
            .any(|j| !self.tree.node(j).selection_off() && self.node_visible_at(j, x, y))
    }

    /// Whether node `i` must keep primary presses / drags instead of letting an enclosing
    /// [`El::selection_group`] arm an empty-space text drag.
    ///
    /// For strict descendants of the group (`inside_group == true`), focusable controls, buttons,
    /// explicit `.hit()` covers, modals, gesture targets, image menus, and selectable text claim
    /// the press. On the group itself or its ancestors (`inside_group == false`), non-press scroll
    /// containers, modals, and caret-browsing / group containers still allow empty-space drags
    /// inside their padding.
    fn blocks_group_empty_drag(&self, i: usize, inside_group: bool) -> bool {
        let n = self.tree.node(i);
        let h = &*n.handlers;
        if h.on_press.is_some()
            || h.on_double_press.is_some()
            || h.on_drag.is_some()
            || h.drag_out.is_some()
            || h.app_drag.is_some()
            || h.pointer_lock.is_some()
            || h.has_long_press()
            || (!n.is_delegated_text_provider() && (n.input.is_some() || n.role() == "textbox"))
            || (n.role() == "button" && (inside_group || n.vis_flags.hit()))
            || n.window_drag() != crate::el::WindowDrag::None
            || self.is_line_widget_child(i)
            || (n.text().is_some_and(|t| !t.cold.links.is_empty()) && !self.node_disabled(i))
            || self.press_keeps_selection(i)
        {
            return true;
        }
        if inside_group {
            return n.focus.enabled
                || n.vis_flags.hit()
                || h.modal.is_some()
                || h.gestures.as_ref().is_some_and(|g| g.takes_gestures())
                || n.vis.cold.get().is_some_and(|c| c.image_menu.is_some())
                || self.is_selectable(i);
        }
        n.focus.enabled
            && n.scroll.is_none()
            && h.modal.is_none()
            && !n.selection_group()
            && !self.is_caret_browsing_node(n)
    }

    /// Nearest visible selectable text and byte offset inside selection group `g` for an
    /// empty-space press at `(x, y)`. Inside a horizontal band (matching `group_point`), picks the
    /// nearest text in that band and resolves `(x, y)` in its layout; in a vertical gap or margin
    /// above or below all bands, anchors at the adjacent edge of the closer band. Returns `None`
    /// when `g` has no visible selectable text.
    fn group_anchor_point(&self, g: usize, x: f32, y: f32) -> Option<(usize, usize)> {
        let mut boxes: Vec<_> = self.group_texts(g).into_iter().filter_map(|j| Some((j, self.shown_box(j)?))).collect();
        if boxes.is_empty() {
            return None;
        }
        rune_core::sort::small_sort_unstable_by(&mut boxes, super::group_box_lt);
        let bands = group_bands(&boxes);
        if let Some(j) = pick_band_text(&boxes, &bands, None, x, y) {
            return Some((j, self.text_index_at(j, x, y)?));
        }
        let texts = |b: &(f32, f32, usize, usize)| boxes[b.2..b.3].iter().map(|t| t.0);
        let above = bands.iter().rfind(|b| b.1 <= y);
        let below = bands.iter().find(|b| b.0 > y);
        match (above, below) {
            (None, Some(b)) => texts(b).min().map(|j| (j, 0)),
            (Some(a), None) => texts(a).max().map(|j| (j, self.content_of(j).len())),
            (Some(a), Some(b)) => {
                if y - a.1 <= b.0 - y {
                    texts(a).max().map(|j| (j, self.content_of(j).len()))
                } else {
                    texts(b).min().map(|j| (j, 0))
                }
            }
            (None, None) => None,
        }
    }

    /// Innermost visible [`El::selection_group`] covering empty whitespace at `(x, y)` and its
    /// nearest selectable text anchor `(node, byte_offset)`, excluding interactive controls,
    /// drag targets, [`El::keeps_text_selection`] regions, disabled selection subtrees, and
    /// overlying hit targets.
    fn group_space_anchor_at(&self, target: Option<usize>, x: f32, y: f32) -> Option<(usize, usize)> {
        if self.modal_blocking_point(x, y).is_some() {
            return None;
        }
        let top_hit = self.top_hit(x, y);
        use std::ops::ControlFlow;
        let order = self.paint.layer_paint_order();
        let mut disabled_descendant: Option<usize> = None;
        let mut blocked_descendant: Option<usize> = None;
        let mut abort = false;
        let mut group: Option<usize> = None;
        let mut step = |i: usize| -> ControlFlow<()> {
            let n = self.tree.node(i);
            let wants_check = n.selection_group()
                || n.focus.preserve_on_press.selection
                || n.role() == "button"
                || (disabled_descendant.is_none() && n.selection_off());
            if !wants_check || !self.node_visible_at(i, x, y) {
                return ControlFlow::Continue(());
            }
            if n.focus.preserve_on_press.selection {
                abort = true;
                return ControlFlow::Break(());
            }
            if n.selection_group() {
                group = Some(i);
                return ControlFlow::Break(());
            }
            if n.role() == "button" && blocked_descendant.is_none() {
                blocked_descendant = Some(i);
            }
            if disabled_descendant.is_none() && n.selection_off() {
                disabled_descendant = Some(i);
            }
            ControlFlow::Continue(())
        };
        if order.is_empty() {
            if let Some(root) = self.tree.root_slot() {
                let _ = crate::runtime::selectable::virtual_selection::order::for_each_rev_preorder(
                    &self.tree,
                    root,
                    &mut step,
                );
            }
        } else {
            for &raw in order.iter().rev() {
                if step(raw as usize).is_break() {
                    break;
                }
            }
        }
        if abort {
            return None;
        }
        let g = group?;
        if blocked_descendant.is_some_and(|b| self.node_holds(g, b)) {
            return None;
        }
        let off_node = disabled_descendant
            .filter(|&c| self.node_holds(g, c))
            .or_else(|| self.tree.node(g).selection_off().then_some(g));
        if let Some(off) = off_node
            && !self.selection_re_enabled_at(off, x, y)
        {
            return None;
        }
        for hit in [top_hit, target].into_iter().flatten() {
            if !self.node_holds(g, hit) && !self.node_holds(hit, g) {
                return None;
            }
            let mut cur = Some(hit);
            while let Some(a) = cur {
                if self.blocks_group_empty_drag(a, a != g && self.node_holds(g, a)) {
                    return None;
                }
                cur = self.tree.node(a).parent();
            }
        }
        let mut cur = Some(g);
        while let Some(a) = cur {
            if self.blocks_group_empty_drag(a, false) {
                return None;
            }
            cur = self.tree.node(a).parent();
        }
        self.group_anchor_point(g, x, y)
    }

    /// Non-touch primary press on empty whitespace inside an [`El::selection_group`]: clears any
    /// active selection and press run immediately, and arms a drag anchored at `(i, at)` that only
    /// starts selecting once pointer travel crosses `CLICK_SLOP`.
    fn selection_down_group_space(&mut self, i: usize, at: usize, x: f32, y: f32) {
        use super::selectable::phase;
        self.edit.selectable.presses.clear();
        let path = self.tree.node(i).path.clone();
        let content = self.content_of(i).to_owned();
        let at = at.min(content.len());
        self.select_step(phase::Event::Arm {
            path: path.to_string(),
            content,
            at,
            arm: phase::Arm::GroupSpace(x, y),
        });
    }

    /// Whether an armed marker press sits inside the currently focused caret-browsing host, so a
    /// bare click on its list marker neither blurs nor moves its caret.
    #[doc(hidden)] pub fn armed_marker_in_focused_caret_host(&self) -> bool {
        let Some(host) = self.caret_browsing_focused_host() else { return false };
        let Some((sel, _, armed)) = self.edit.selectable.phase.drag_selection() else { return false };
        armed == Some(super::selectable::phase::Arm::Marker)
            && self.live(&sel.path).is_some_and(|i| self.caret_browsing_host_of(i) == Some(host))
    }

    /// The selection side of a primary press on `target` at (x, y): it starts or clears a
    /// selection, unless the press is on an [`El::keeps_text_selection`] element. Uses the active
    /// pointer modality (`is_touch_input()`).
    #[doc(hidden)] pub fn press_selection(&mut self, target: Option<usize>, x: f32, y: f32) {
        let touch = self.pointer.is_touch_input();
        self.press_selection_for(target, x, y, touch);
    }

    /// Like [`Self::press_selection`] with an explicit `touch` modality so a mouse click arriving
    /// while a finger is down still applies `CLICK_SLOP`.
    #[doc(hidden)] pub fn press_selection_for_impl(&mut self, target: Option<usize>, x: f32, y: f32, touch: bool) {
        if target.or_else(|| self.top_hit(x, y)).is_some_and(|t| self.press_keeps_selection(t)) { return; }
        let wait_slop = !touch && target.is_some_and(|t| self.tree.node(t).handlers.click_slop.is_some());
        if let Some(i) = self.selectable_at(x, y) {
            self.selection_down_with_primary(Some(i), target, x, y, touch, wait_slop);
        } else if let Some(i) = self.marker_anchor_at(x, y) {
            self.selection_down_marker(i, x, y, touch);
        } else if !touch && let Some((i, at)) = self.group_space_anchor_at(target, x, y) {
            self.selection_down_group_space(i, at, x, y);
        } else {
            self.selection_down(None, x, y, touch, false);
        }
    }

    /// The selection's focus comes before its anchor.
    #[doc(hidden)] pub fn selection_backward(&self) -> bool {
        if self.is_host_selection() { return self.host_selection_backward(); }
        let Some(h) = self.selection_holder_end() else { return false };
        match self.focus_holder_end(h) {
            Some(f) if f != h => self.tree_order(f) < self.tree_order(h),
            Some(_) => self.edit.selectable.phase.selection().is_some_and(|s| s.focus < s.anchor),
            None => false,
        }
    }
}
