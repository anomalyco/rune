//! Grab, move, and release touch selection handles in fields and selectable text.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use super::Handle;
use crate::runtime::selectable::virtual_selection::EndRef;
use crate::runtime::selectable::{Unit, phase};
use crate::runtime::{AppDriver, RuntimeCore, input_click, merge};

/// Explicit state of an in-progress native handle drag, owned by `TextInputState`.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum HandleDrag {
    #[default]
    Idle,
    /// Dragging a handle on focused `text_input` at `(path, handle, fixed, pos)`.
    Field(Box<(Box<str>, Handle, usize, (f32, f32))>),
    /// Dragging `Start` or `End` of an `El::selectable` selection.
    Selectable { handle: Handle, pos: (f32, f32) },
    /// Host-driven handle drag inside `group_path`: pumps `edge_scroll` without mutating selection.
    Host(Box<(Box<str>, (f32, f32))>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<HandleDrag>() <= 16);

impl HandleDrag {
    #[inline]
    fn field(path: &str, handle: Handle, fixed: usize, pos: (f32, f32)) -> Self {
        Self::Field(Box::new((path.into(), handle, fixed, pos)))
    }
    #[inline]
    #[doc(hidden)] pub fn host(group_path: &str, pos: (f32, f32)) -> Self {
        Self::Host(Box::new((group_path.into(), pos)))
    }
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool { !matches!(self, Self::Idle) }
    #[inline]
    #[doc(hidden)] pub fn pos(&self) -> Option<(f32, f32)> {
        match self {
            Self::Idle => None,
            Self::Field(f) => Some(f.3),
            Self::Selectable { pos, .. } => Some(*pos),
            Self::Host(h) => Some(h.1),
        }
    }
    #[inline]
    #[doc(hidden)] pub fn field_path(&self) -> Option<&str> {
        match self { Self::Field(f) => Some(f.0.as_ref()), _ => None }
    }
    #[inline]
    #[doc(hidden)] pub fn host_group_path(&self) -> Option<&str> {
        match self { Self::Host(h) => Some(h.0.as_ref()), _ => None }
    }
    #[inline]
    #[doc(hidden)] pub fn is_host(&self) -> bool { matches!(self, Self::Host(_)) }
    #[inline]
    #[doc(hidden)] pub fn is_selectable(&self) -> bool { matches!(self, Self::Selectable { .. }) }
}

/// Next UTF-8 char boundary strictly after `byte` in `text`, or `None` at end.
fn next_char_boundary(text: &str, byte: usize) -> Option<usize> {
    let at = text.floor_char_boundary(byte.min(text.len()));
    text.get(at..)?.chars().next().map(|c| at + c.len_utf8())
}

/// Previous UTF-8 char boundary strictly before `byte` in `text`, or `None` at 0.
fn prev_char_boundary(text: &str, byte: usize) -> Option<usize> {
    let at = text.floor_char_boundary(byte.min(text.len()));
    text.get(..at)?.chars().next_back().map(|c| at - c.len_utf8())
}

/// Maximum byte offset strictly before `fixed` in `e` that does not split an atomic pill.
fn prev_field_stop(e: &crate::edit::TextEdit, fixed: usize) -> Option<usize> {
    let mut stop = prev_char_boundary(&e.text, fixed)?;
    for (r, _) in e.pills() {
        if r.start < stop && stop < r.end {
            stop = r.start;
        }
    }
    Some(stop)
}

/// Minimum byte offset strictly after `fixed` in `e` that does not split an atomic pill.
fn next_field_stop(e: &crate::edit::TextEdit, fixed: usize) -> Option<usize> {
    let mut stop = next_char_boundary(&e.text, fixed)?;
    for (r, _) in e.pills() {
        if r.start < stop && stop < r.end {
            stop = r.end;
        }
    }
    Some(stop)
}

impl RuntimeCore {
    /// Starts dragging `handle` at window point `(window_x, window_y)`. Returns `true` when a
    /// matching field or selectable text selection accepted the grab.
    #[doc(hidden)] pub fn touch_handle_grab(&mut self, handle: Handle, window_x: f32, window_y: f32) -> bool {
        let zoom = self.host.zoom.k.max(1e-4);
        self.touch_handle_grab_view(handle, window_x / zoom, window_y / zoom)
    }

    /// Starts dragging `handle` at logical view point `(x, y)` (before zoom). Returns `true` when
    /// a matching field or selectable text selection accepted the grab.
    #[doc(hidden)] pub fn touch_handle_grab_view(&mut self, handle: Handle, x: f32, y: f32) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        let pos = (x, y);
        self.edit.stop_edge_scroll();
        self.edit.handle_drag = HandleDrag::Idle;

        if let Some(i) = self.focused_index()
            && !self.subtree_exiting(i)
            && !self.node_disabled(i)
            && self.allowed(i)
            && let Some(inp) = self.tree.node(i).input.as_deref()
            && inp.access.is_some()
            && let Some((a, b)) = super::field_touch_range(&inp.edit)
        {
            let read_only = self.is_node_read_only(i);
            let path = self.tree.node(i).path.clone();
            match handle {
                Handle::Caret if !read_only => {
                    self.edit.handle_drag = HandleDrag::field(path.as_str(), Handle::Caret, 0, pos);
                    return true;
                }
                Handle::Start if a < b => {
                    self.edit.handle_drag = HandleDrag::field(path.as_str(), Handle::Start, b, pos);
                    return true;
                }
                Handle::End if a < b => {
                    self.edit.handle_drag = HandleDrag::field(path.as_str(), Handle::End, a, pos);
                    return true;
                }
                _ => {}
            }
        }

        if handle == Handle::Caret {
            return false;
        }
        if self.orient_selectable_for_handle(handle) {
            self.edit.handle_drag = HandleDrag::Selectable { handle, pos };
            return true;
        }
        false
    }

    /// Ensures `sel.anchor` holds the fixed opposite end and `sel.focus` / `sel.far` holds the
    /// end being dragged (`handle`), returning `false` when no non-empty selectable selection exists.
    fn orient_selectable_for_handle(&mut self, handle: Handle) -> bool {
        let Some(h) = self.selection_holder_end() else { return false };
        let Some(f) = self.focus_holder_end(h) else { return false };
        let Some(sel) = self.edit.selectable.phase.selection() else { return false };
        let is_forward = if h == f {
            if sel.anchor == sel.focus {
                return false;
            }
            sel.anchor < sel.focus
        } else {
            self.tree_order(h) < self.tree_order(f)
        };
        // Dragging `End` wants `anchor` at the start (forward); dragging `Start` wants `anchor`
        // at the end (backward).
        let want_forward = handle == Handle::End;
        if is_forward != want_forward {
            if let Some(sel) = self.edit.selectable.phase.selection_mut() {
                if let Some(mut far) = sel.far.take() {
                    std::mem::swap(&mut sel.path, &mut far.path);
                    std::mem::swap(&mut sel.content, &mut far.content);
                    std::mem::swap(&mut sel.anchor_end, &mut far.end);
                    std::mem::swap(&mut sel.anchor, &mut sel.focus);
                    sel.far = Some(far);
                } else {
                    std::mem::swap(&mut sel.anchor, &mut sel.focus);
                }
                sel.origin = (sel.anchor, sel.anchor);
            }
            self.seal_between();
        }
        true
    }

    /// Moves the currently grabbed handle to window point `(window_x, window_y)`. Returns `true`
    /// when the selection or caret moved.
    #[doc(hidden)] pub fn touch_handle_drag(
        &mut self,
        app: &mut dyn AppDriver,
        window_x: f32,
        window_y: f32,
    ) -> bool {
        let zoom = self.host.zoom.k.max(1e-4);
        self.touch_handle_drag_view(app, window_x / zoom, window_y / zoom)
    }

    /// Moves the currently grabbed handle to logical view point `(x, y)` (before zoom). Returns
    /// `true` when the selection or caret moved.
    #[doc(hidden)] pub fn touch_handle_drag_view(
        &mut self,
        app: &mut dyn AppDriver,
        x: f32,
        y: f32,
    ) -> bool {
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        match &mut self.edit.handle_drag {
            HandleDrag::Idle | HandleDrag::Host(_) => return false,
            HandleDrag::Field(f) => f.3 = (x, y),
            HandleDrag::Selectable { pos, .. } => *pos = (x, y),
        }
        let changed = match &self.edit.handle_drag {
            HandleDrag::Field(_) => self.drag_field_handle_view(app, x, y),
            HandleDrag::Selectable { .. } => {
                let changed = self.drag_selectable_handle_view(x, y);
                if changed {
                    let heard = self.selection_changes(app);
                    self.frame.queue.extend(heard);
                    self.commit.dirty = true;
                }
                changed
            }
            HandleDrag::Idle | HandleDrag::Host(_) => false,
        };
        self.edge_scroll_moved(x, y);
        changed
    }

    /// Releases any grabbed selection handle and stops edge scroll.
    #[doc(hidden)] pub fn touch_handle_release(&mut self) {
        if matches!(&self.edit.handle_drag, HandleDrag::Field(f) if f.1 == Handle::Caret) {
            self.edit.bump_touch_selection_rev();
        }
        self.edit.handle_drag = HandleDrag::Idle;
        self.edit.stop_edge_scroll();
    }

    /// Moves a grabbed field handle to view point `(x, y)`, stopping short of the opposite end.
    #[doc(hidden)] pub fn drag_field_handle_view_impl(
        &mut self,
        app: &mut dyn AppDriver,
        x: f32,
        y: f32,
    ) -> bool {
        let (handle, fixed, live_i) = {
            let HandleDrag::Field(f) = &self.edit.handle_drag else { return false };
            let live_i = (self.kbd.focus.path() == Some(f.0.as_ref())).then(|| self.live(&f.0)).flatten();
            (f.1, f.2, live_i)
        };
        let Some(i) = live_i else {
            self.touch_handle_release();
            return false;
        };
        if self.node_disabled(i)
            || !self.allowed(i)
            || (handle == Handle::Caret && self.is_node_read_only(i))
        {
            self.touch_handle_release();
            return false;
        }
        self.fill_text_near_node(i);
        let (
            selection_change,
            access,
            single,
            inp_secure,
            node_secure,
            revealed_override,
            overrides,
            geometry,
            layout,
        ) = {
            let n = self.tree.node(i);
            let Some(inp) = n.input.as_deref() else {
                self.touch_handle_release();
                return false;
            };
            let Some(access) = inp.access.clone() else {
                self.touch_handle_release();
                return false;
            };
            (
                inp.selection_change.clone(),
                access,
                inp.single_line,
                inp.edit.is_secure(),
                n.is_secure() || self.tree.node_is_secure(i),
                inp.revealed_override,
                input_click::ViewEditOverrides::from_input(inp),
                inp.geometry.clone(),
                n.text_layout().cloned(),
            )
        };
        let geom_point = geometry.as_ref().and_then(|_| self.input_geometry_point(i, x, y));
        let layout_point = layout.as_ref().and_then(|_| self.input_text_point(i, x, y));
        if geom_point.is_none() && layout_point.is_none() {
            return false;
        }
        // Dragging the caret handle mid-composition commits the preedit first, just like a tap in
        // the field; the layout being hit already shows the composed text in place.
        let mut finished_ime = false;
        if handle == Handle::Caret && self.composing(app) {
            let mut one = self.transaction(app);
            one.commit = one.commit.instant();
            self.finish_ime_before_edit(app, &mut one);
            self.latch_requests(app, &mut one);
            merge(&mut self.frame.pending, one);
            finished_ime = !self.composing(app);
            if finished_ime {
                self.commit.dirty = true;
            }
        }
        let s = self.env.scale;
        let (changed, has_sel) = {
            let Some(e) = access(app.states()) else {
                self.touch_handle_release();
                return finished_ime;
            };
            e.set_single_line(single);
            if inp_secure && !e.is_secure() {
                e.set_secure(true);
            }
            if let Some(rev) = revealed_override {
                e.set_revealed(rev);
            }
            if e.preedit().is_some() {
                return finished_ime;
            }
            let mut e = input_click::EditOverrideGuard::new(e, overrides);
            let Some(h) = input_click::resolve_input_hit(
                &e,
                geometry.as_deref().zip(geom_point),
                layout.as_ref().zip(layout_point),
                s,
                single,
            ) else {
                return finished_ime;
            };
            let at = input_click::unit_at(&e, h, Unit::Char).0;
            let before = (e.anchor, e.focus);
            let prev_affinity = e.affinity;
            match handle {
                Handle::Caret => {
                    e.set_caret(at);
                    e.affinity = h.side;
                }
                Handle::Start => {
                    let fixed = fixed.min(e.text.len());
                    let Some(max_start) = prev_field_stop(&e, fixed) else { return false };
                    let start = at.min(max_start);
                    e.set_selection(fixed, start);
                }
                Handle::End => {
                    let fixed = fixed.min(e.text.len());
                    let Some(min_end) = next_field_stop(&e, fixed) else { return false };
                    let end = at.max(min_end);
                    e.set_selection(fixed, end);
                }
            }
            if (e.anchor, e.focus) == before && e.affinity == prev_affinity {
                (false, false)
            } else {
                e.break_history_group();
                (true, e.has_any_selection())
            }
        };
        if changed {
            self.edit.caret_blink.activity();
            if let Some(f) = selection_change {
                let mut one = self.transaction(app);
                one.commit = one.commit.instant();
                f(app.states(), &mut one);
                self.commit.note_state_mutated();
                self.latch_requests(app, &mut one);
                merge(&mut self.frame.pending, one);
            }
            #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
            if !inp_secure && !node_secure && has_sel {
                self.primary_selection_changed();
            }
            self.commit.dirty = true;
        }
        #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
        let _ = (node_secure, has_sel);
        changed || finished_ime
    }

    /// Moves a grabbed `El::selectable` handle to view point `(x, y)`, stopping short of the
    /// opposite end so the selection never inverts or collapses.
    #[doc(hidden)] pub fn drag_selectable_handle_view(&mut self, x: f32, y: f32) -> bool {
        let HandleDrag::Selectable { handle, .. } = self.edit.handle_drag else {
            return false;
        };
        let Some(h) = self.selection_holder_end() else {
            self.touch_handle_release();
            return false;
        };
        let Some(fixed) = self.edit.selectable.phase.selection().map(|s| s.anchor) else {
            self.touch_handle_release();
            return false;
        };
        let g = self.end_group_path(h).and_then(|gp| self.live(gp));
        let Some((mut j, mut at)) = (match (g, h) {
            (Some(g), _) => self.group_point(g, h, x, y),
            (None, EndRef::Mounted(hi)) => {
                self.ensure_text_layout(hi);
                self.text_index_at(hi, x, y).map(|at| (hi, at))
            }
            (None, EndRef::Offscreen(..)) => None,
        }) else {
            return false;
        };

        let h_ord = self.tree_order(h);
        let j_ord = self.tree_order(EndRef::Mounted(j));
        let h_len = self.end_content(h).len();

        match handle {
            Handle::End => {
                if j_ord < h_ord || (j_ord == h_ord && at <= fixed) {
                    let EndRef::Mounted(hi) = h else { return false };
                    let Some(min_end) = next_char_boundary(self.content_of(hi), fixed) else {
                        return false;
                    };
                    j = hi;
                    at = min_end;
                } else if j_ord > h_ord && at == 0 && fixed >= h_len
                    && !self.has_selectable_text_between(g, h, EndRef::Mounted(j))
                {
                    let Some(min_end) = next_char_boundary(self.content_of(j), 0) else {
                        return false;
                    };
                    at = min_end;
                }
            }
            Handle::Start => {
                if j_ord > h_ord || (j_ord == h_ord && at >= fixed) {
                    let EndRef::Mounted(hi) = h else { return false };
                    let Some(max_start) = prev_char_boundary(self.content_of(hi), fixed) else {
                        return false;
                    };
                    j = hi;
                    at = max_start;
                } else if j_ord < h_ord && at >= self.content_of(j).len() && fixed == 0
                    && !self.has_selectable_text_between(g, EndRef::Mounted(j), h)
                {
                    let Some(max_start) = prev_char_boundary(self.content_of(j), self.content_of(j).len()) else {
                        return false;
                    };
                    at = max_start;
                }
            }
            Handle::Caret => return false,
        }

        let same_as_anchor = EndRef::Mounted(j) == h;
        let far_info = (!same_as_anchor).then(|| (self.tree.node(j).path.clone(), self.content_of(j).to_owned()));
        let changed = if let Some(sel) = self.edit.selectable.phase.selection_mut() {
            if let Some((path, content)) = far_info {
                let was_same = sel.far.as_ref().is_some_and(|f| f.path == path) && sel.focus == at;
                if was_same {
                    false
                } else {
                    sel.focus = at;
                    sel.far = Some(phase::Far::new(path.to_string(), content));
                    true
                }
            } else {
                let was_same = sel.far.is_none() && sel.focus == at;
                if was_same {
                    false
                } else {
                    sel.focus = at;
                    sel.far = None;
                    true
                }
            }
        } else {
            false
        };
        if changed {
            self.edit.selectable.bump_revision();
            self.seal_between();
        }
        changed
    }
}
