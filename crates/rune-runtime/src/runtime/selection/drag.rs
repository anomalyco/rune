//! Text selection drag-and-drop for `text_input` and read-only selectable text (`El::selectable` /
//! `El::selection_group`): dragging selected text within the same editable field (move or copy via
//! `Alt` on macOS / `Ctrl` on Windows & Linux), dragging into another editable text field,
//! copy-only dragging of read-only selectable text, handing off to OS `drag_out`
//! (`DragItem::text`) when leaving the window, and inserting external text drags at the hovered
//! caret offset.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

#[doc(hidden)] pub mod apply;
mod selectable;
mod state;

#[doc(hidden)] pub use state::{DropCaret, TextDragDrop, TextDragState};
use state::{ActiveSource, PendingOsMove, PendingSource, TextDragPhase};

use super::click::{hit, unit_at};
use super::selectable::Unit;
use super::*;

impl RuntimeCore {
    /// Whether the platform copy-drag modifier is currently held (`Alt` on macOS, `Ctrl` on
    /// Windows and Linux).
    #[inline]
    #[doc(hidden)] pub fn text_drag_copy_modifier(&self) -> bool {
        if self.kbd.key_platform == crate::KeyPlatform::Mac {
            self.kbd.held_mods.alt
        } else {
            self.kbd.held_mods.ctrl
        }
    }

    /// Whether node `i` is a live, allowed, editable `text_input` capable of receiving a text drop.
    #[doc(hidden)] pub fn can_drop_text_into_input(&self, i: usize) -> bool {
        if !self.pointer.text_drag_and_drop { return false; }
        let Some(n) = self.tree.get_node(i) else { return false };
        let Some(inp) = n.input.as_deref() else { return false };
        inp.accepts_text_drop
            && inp.access.is_some()
            && !self.subtree_exiting(i)
            && self.allowed(i)
            && !self.node_disabled(i)
            && !self.is_node_read_only(i)
    }

    /// Whether node `i` is a live, allowed, non-secure `text_input` or read-only selectable text
    /// node with selection drag enabled.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn can_drag_selection_out(&self, i: usize) -> bool {
        if !self.pointer.text_drag_and_drop { return false; }
        let Some(n) = self.tree.get_node(i) else { return false };
        if self.subtree_exiting(i)
            || !self.allowed(i)
            || self.node_disabled(i)
            || self.tree.node_is_secure(i)
        {
            return false;
        }
        match n.input.as_deref() {
            Some(inp) => inp.drag_selection && !inp.edit.is_secure(),
            None => self.is_selectable(i) && n.text().is_some_and(|t| !t.cold.no_drag_selection),
        }
    }

    /// Returns the non-empty primary selection `(a, b)` of focused non-secure `text_input` node `ji`
    /// when window point `(x, y)` lies strictly inside one of its rendered selection boxes.
    #[doc(hidden)] pub fn point_in_input_selection(&self, ji: usize, x: f32, y: f32) -> Option<(usize, usize)> {
        if !self.pointer.text_drag_and_drop { return None; }
        let n = self.tree.get_node(ji)?;
        let inp = n.input.as_deref()?;
        if !inp.drag_selection
            || !inp.edit.focused
            || self.kbd.focus.path() != Some(n.path.as_str())
            || self.node_disabled(ji)
            || !self.allowed(ji)
            || inp.edit.is_secure()
            || self.tree.node_is_secure(ji)
            || inp.edit.preedit().is_some()
        {
            return None;
        }
        let (a, b) = inp.edit.range();
        if a >= b {
            return None;
        }
        let [tx, ty] = self.input_text_point(ji, x, y)?;
        let laid = n.text_layout()?;
        let flow = laid.view();
        let s = self.env.scale;
        let (da, db) = inp.edit.display_selection_range(a, b);
        if da >= db {
            return None;
        }
        let (px, py) = (tx * s, ty * s);
        let inside = flow.range_boxes(da, db, true).into_iter().any(|(bb, _)| {
            px >= bb.x0 && px <= bb.x1 && py >= bb.y0 && py <= bb.y1
        });
        inside.then_some((a, b))
    }

    /// Attempts to arm a pending text selection drag for a single primary press at `at` on
    /// `text_input` node `ji`. Returns `true` when the press landed inside an existing non-empty
    /// selection and is now waiting for drag-threshold travel or plain-click release.
    #[doc(hidden)] pub fn try_arm_text_drag(
        &mut self,
        ji: usize,
        (x, y): (f32, f32),
        direct: bool,
        clicks: u8,
        shift: bool,
        additive: bool,
    ) -> bool {
        if shift || additive || clicks != 1 {
            return false;
        }
        self.fill_text_near_node(ji);
        let Some(sel) = self.point_in_input_selection(ji, x, y) else {
            return false;
        };
        let n = self.tree.node(ji);
        let Some(inp) = n.input.as_deref() else { return false };
        if direct && inp.on_input_press.is_some() {
            return false;
        }
        if direct && inp.on_pill_press.is_some() && self.input_pill_at(ji, x, y).is_some() {
            return false;
        }
        let read_only = self.is_node_read_only(ji) || inp.access.is_none();
        let threshold = n.handlers.drag_threshold.unwrap_or(crate::drag_out::DRAG_THRESHOLD);
        let path = n.path.to_string();
        self.edit.text_drag.arm(path, (x, y), threshold, direct, read_only, sel);
        true
    }

    /// Computes the snapped drop-caret `(byte, affinity)` in `text_input` node `ji` for window
    /// point `(x, y)`.
    #[doc(hidden)] pub fn input_drop_caret_at(
        &mut self,
        ji: usize,
        x: f32,
        y: f32,
    ) -> Option<(usize, crate::text::Affinity)> {
        self.fill_text_near_node(ji);
        let n = self.tree.get_node(ji)?;
        let inp = n.input.as_deref()?;
        let laid = n.text_layout()?;
        let [tx, ty] = self.input_text_point(ji, x, y)?;
        let h = hit(&inp.edit, laid.view(), tx, ty, self.env.scale, inp.single_line);
        let byte = unit_at(&inp.edit, h, Unit::Char).0;
        Some((byte, h.side))
    }

    /// Resolves the live drop-caret target under window point `(x, y)` for an active in-window
    /// text selection drag. Returns `None` when hovering outside any editable field, over a
    /// read-only/disabled field, or back inside `own_input`'s selected range.
    fn text_drag_drop_target_at(
        &mut self,
        x: f32,
        y: f32,
        own_input: Option<(&str, (usize, usize))>,
    ) -> Option<DropCaret> {
        let top = self.top_hit(x, y)?;
        let ji = self.textbox_input(top)?;
        if !self.can_drop_text_into_input(ji) {
            return None;
        }
        let (byte, side) = self.input_drop_caret_at(ji, x, y)?;
        let path = self.tree.node(ji).path.as_str();
        if let Some((source_path, source_sel)) = own_input
            && path == source_path
            && byte >= source_sel.0
            && byte <= source_sel.1
        {
            return None;
        }
        Some(DropCaret { path: path.to_owned(), byte, side })
    }

    /// Advances a pending or active text selection drag on pointer movement to `(x, y)`.
    /// When `allow_start_and_handoff` is `false` (during a button release), pending presses stay
    /// pending for plain-click collapse and active drags never start a new OS drag-out.
    #[doc(hidden)] pub fn step_text_drag_move_impl(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        allow_start_and_handoff: bool,
    ) {
        enum PendingAction {
            None,
            Wait,
            Cancel,
            StartInput { source_path: String, read_only: bool, selection: (usize, usize) },
            StartSelectable {
                source_path: String,
                down: (f32, f32),
                revision: u64,
                on_link: bool,
                wait_slop: bool,
            },
        }
        let pending = match &self.edit.text_drag.phase {
            TextDragPhase::Pending { source_path, down, threshold, source } => match source {
                PendingSource::Input { read_only, selection, .. } => {
                    if allow_start_and_handoff && crate::drag_out::past_threshold(*down, (x, y), *threshold) {
                        PendingAction::StartInput {
                            source_path: source_path.clone(),
                            read_only: *read_only,
                            selection: *selection,
                        }
                    } else {
                        PendingAction::Wait
                    }
                }
                PendingSource::Selectable { revision, on_link, wait_slop } => {
                    if self.edit.selectable.revision != *revision {
                        PendingAction::Cancel
                    } else if allow_start_and_handoff && crate::drag_out::past_threshold(*down, (x, y), *threshold) {
                        PendingAction::StartSelectable {
                            source_path: source_path.clone(),
                            down: *down,
                            revision: *revision,
                            on_link: *on_link,
                            wait_slop: *wait_slop,
                        }
                    } else {
                        PendingAction::Wait
                    }
                }
            },
            _ => PendingAction::None,
        };
        match pending {
            PendingAction::Wait => return,
            PendingAction::Cancel => {
                self.edit.text_drag.cancel();
                self.finish_cancelled_text_drag();
                return;
            }
            PendingAction::StartInput { source_path, read_only, selection } => {
                let drag_image = self.resolve_input_drag_image(app, &source_path).map(Box::new);
                self.edit.input_click.clear_last();
                self.pointer.long_press.disarm_mouse();
                self.pointer.scroll_drag.clear_pending();
                self.edit.text_drag.phase = TextDragPhase::Active {
                    source_path,
                    source: ActiveSource::Input { read_only, selection },
                    target: None,
                    outside_attempted: false,
                    drag_image,
                };
            }
            PendingAction::StartSelectable { source_path, down, revision, on_link, wait_slop } => {
                let valid = self.selectable_drag_source_valid(&source_path, revision);
                let content = valid
                    .then(|| self.extract_selectable_drag_content(app, &source_path, revision))
                    .flatten();
                let Some((plain, html)) = content else {
                    self.edit.text_drag.cancel();
                    if valid {
                        self.collapse_pending_selectable_drag(&source_path, down, down, on_link, wait_slop);
                    }
                    self.finish_cancelled_text_drag();
                    return;
                };
                self.edit.selectable.presses.clear();
                self.pointer.clear_press_clicks();
                self.pointer.long_press.disarm_mouse();
                self.pointer.scroll_drag.clear_pending();
                if let Some(held) = self.pointer.press.held_mut() {
                    held.moved = true;
                }
                let drag_image = self.resolve_selectable_drag_image(app, &source_path).map(Box::new);
                self.edit.text_drag.phase = TextDragPhase::Active {
                    source_path,
                    source: ActiveSource::Selectable { revision, plain, html },
                    target: None,
                    outside_attempted: false,
                    drag_image,
                };
            }
            PendingAction::None => {}
        }

        enum ActiveInfo {
            Input { source_path: String, selection: (usize, usize), outside_attempted: bool },
            Selectable { source_path: String, revision: u64, outside_attempted: bool },
        }
        let active = match &self.edit.text_drag.phase {
            TextDragPhase::Active { source_path, source, outside_attempted, .. } => match source {
                ActiveSource::Input { selection, .. } => ActiveInfo::Input {
                    source_path: source_path.clone(),
                    selection: *selection,
                    outside_attempted: *outside_attempted,
                },
                ActiveSource::Selectable { revision, .. } => ActiveInfo::Selectable {
                    source_path: source_path.clone(),
                    revision: *revision,
                    outside_attempted: *outside_attempted,
                },
            },
            _ => return,
        };
        let (source_valid, outside_attempted, own_input) = match &active {
            ActiveInfo::Input { source_path, selection, outside_attempted } => {
                let valid = self.live_index(source_path).is_some_and(|si| {
                    !self.node_disabled(si)
                        && self.tree.node(si)
                            .input
                            .as_deref()
                            .is_some_and(|inp| !inp.edit.is_secure() && !self.tree.node_is_secure(si))
                });
                (valid, *outside_attempted, Some((source_path.as_str(), *selection)))
            }
            ActiveInfo::Selectable { source_path, revision, outside_attempted } => {
                (self.selectable_drag_source_valid(source_path, *revision), *outside_attempted, None)
            }
        };
        if !source_valid {
            self.edit.text_drag.cancel();
            self.finish_cancelled_text_drag();
            return;
        }

        if !self.in_viewport(x, y) {
            if let TextDragPhase::Active { target, outside_attempted: attempted, .. } =
                &mut self.edit.text_drag.phase
            {
                *target = None;
                if allow_start_and_handoff && !*attempted {
                    *attempted = true;
                }
            }
            if allow_start_and_handoff && !outside_attempted {
                self.handoff_text_drag_to_drag_out_impl((x, y));
            }
            return;
        }

        let next_target = self.text_drag_drop_target_at(x, y, own_input);
        if let TextDragPhase::Active { target, outside_attempted: attempted, .. } =
            &mut self.edit.text_drag.phase
        {
            *attempted = false;
            *target = next_target;
        }
    }

    fn emit_text_drag_out(
        &mut self,
        si: usize,
        source_path: String,
        item: crate::DragItem,
        at: (f32, f32),
    ) {
        let n = self.tree.node(si);
        let node_path = n.path.clone();
        let bounds = self.offset_xywh_for_presented(
            si,
            self.paint
                .drawn
                .get(si)
                .copied()
                .unwrap_or_else(|| self.target_rect_in_window(si)),
        );
        let clip = self.presented_clip_for(
            si,
            self.screen_clip_of_parent(n.parent()).map(|v| v / self.env.scale),
            false,
        );
        let (x0, y0) = (bounds[0].max(clip[0]), bounds[1].max(clip[1]));
        let rect = [
            x0,
            y0,
            ((bounds[0] + bounds[2]).min(clip[2]) - x0).max(0.0),
            ((bounds[1] + bounds[3]).min(clip[3]) - y0).max(0.0),
        ];
        self.pointer.note_button_up(crate::PointerButton::Primary);
        self.drop_press();
        self.pointer_leave();
        log_event!(self, "text-drag-out {source_path}");
        self.drop_drag_out_request();
        self.frame.queue.push(Action::DragStart(node_path));
        self.pointer.drag_out_request = Some(crate::drag_out::DragOutStart {
            path: source_path,
            item,
            rect,
            bounds,
            press: at,
        });
    }

    /// Hands an active in-window text selection drag off to an OS `drag_out` session carrying
    /// `DragItem::text(selected_text)` (plus `text/html` when available, and `allow_move` only for
    /// writable text fields). Never starts on secure fields or when OS drags are unsupported.
    #[doc(hidden)] pub fn handoff_text_drag_to_drag_out_impl(&mut self, at: (f32, f32)) -> bool {
        if !self.pointer.os_drag || !self.pointer.text_drag_and_drop {
            return false;
        }
        let selectable_si = match &self.edit.text_drag.phase {
            TextDragPhase::Active {
                source_path,
                source: ActiveSource::Selectable { revision, plain, .. },
                ..
            } => {
                if plain.is_empty() || !self.selectable_drag_source_valid(source_path, *revision) {
                    return false;
                }
                let Some(si) = self.live_index(source_path) else { return false };
                Some(si)
            }
            _ => None,
        };
        if let Some(si) = selectable_si {
            let TextDragPhase::Active {
                source_path,
                source: ActiveSource::Selectable { plain, html, .. },
                drag_image,
                ..
            } = std::mem::take(&mut self.edit.text_drag.phase)
            else {
                return false;
            };
            let mut item = crate::DragItem::new().text(plain);
            if let Some(html) = html && !html.is_empty() {
                item = item.data("text/html", html.into_bytes());
            }
            if let Some(image) = drag_image {
                item = item.image(*image);
            }
            self.edit.text_drag.pending_os_move = None;
            self.edit.selectable.presses.clear();
            self.emit_text_drag_out(si, source_path, item, at);
            return true;
        }
        let (source_path, read_only, selection) = match &self.edit.text_drag.phase {
            TextDragPhase::Active {
                source_path,
                source: ActiveSource::Input { read_only, selection },
                ..
            } => (source_path.clone(), *read_only, *selection),
            _ => return false,
        };
        let Some(si) = self.live_index(&source_path) else {
            return false;
        };
        let Some(inp) = self.tree.node(si).input.as_deref() else {
            return false;
        };
        if self.node_disabled(si) || inp.edit.is_secure() || self.tree.node_is_secure(si) {
            return false;
        }
        let (a, b) = inp.edit.range();
        if a >= b {
            return false;
        }
        let plain = match &inp.pill_copy_text {
            Some(f) => inp.edit.selected_with_pills(|id| f(id)),
            None => inp.edit.selected().to_owned(),
        };
        if plain.is_empty() {
            return false;
        }
        let mut item = crate::DragItem::new().text(plain.clone());
        if inp.edit.is_rich() {
            let html = inp.edit.selected_html();
            if !html.is_empty() {
                item = item.data("text/html", html.into_bytes());
            }
        }
        if !read_only {
            item = item.allow_move();
        }
        if let TextDragPhase::Active { drag_image: Some(image), .. } =
            std::mem::take(&mut self.edit.text_drag.phase)
        {
            item = item.image(*image);
        }
        self.edit.text_drag.pending_os_move = (!read_only).then(|| PendingOsMove {
            path: source_path.clone(),
            range: selection,
            plain,
        });
        self.edit.input_click.clear();
        self.emit_text_drag_out(si, source_path, item, at);
        true
    }

    /// Finishes a pending or active text selection drag on primary button release at `(x, y)`.
    /// Returns `true` when the release belonged to a text drag state (either collapsing a plain
    /// click inside the selection or committing/cancelling an active drag).
    #[doc(hidden)] pub fn finish_text_drag_on_release_impl(&mut self, x: f32, y: f32) -> bool {
        match std::mem::take(&mut self.edit.text_drag.phase) {
            TextDragPhase::Idle => false,
            TextDragPhase::Pending { source_path, down, source, .. } => match source {
                PendingSource::Input { direct, .. } => {
                    let mods = self.kbd.held_mods;
                    self.edit.caret_blink.activity();
                    self.edit.input_click.push_down_step(source_path.clone(), 1, mods, direct, false);
                    self.frame.queue.push(Action::Focus(source_path, x, y));
                    true
                }
                PendingSource::Selectable { revision, on_link, wait_slop } => {
                    if self.edit.selectable.revision == revision
                        && matches!(
                            self.edit.selectable.phase,
                            super::selectable::phase::Phase::Placed(_)
                                | super::selectable::phase::Phase::Keyboard(_)
                        )
                    {
                        self.collapse_pending_selectable_drag(
                            &source_path,
                            down,
                            (x, y),
                            on_link,
                            wait_slop,
                        );
                    } else {
                        self.finish_cancelled_text_drag();
                    }
                    true
                }
            },
            TextDragPhase::Active { source_path, source, target, .. } => match source {
                ActiveSource::Input { read_only, selection } => {
                    let copy = read_only || self.text_drag_copy_modifier();
                    let resolved = if self.in_viewport(x, y) {
                        self.text_drag_drop_target_at(x, y, Some((&source_path, selection))).or(target)
                    } else {
                        None
                    };
                    if let Some(drop_caret) = resolved {
                        self.frame.queue.push(Action::TextDrag(Box::new(TextDragDrop {
                            source_path,
                            target_path: drop_caret.path,
                            source_range: selection,
                            drop_offset: drop_caret.byte,
                            copy,
                            source_read_only: read_only,
                            plain_text: None,
                        })));
                    } else if self.in_viewport(x, y)
                        && self.has_explicit_text_drop_at(x, y)
                        && let Some(si) = self.live_index(&source_path)
                        && let Some(inp) = self.tree.node(si).input.as_deref()
                        && !inp.edit.is_secure()
                        && !self.tree.node_is_secure(si)
                    {
                        let plain = match &inp.pill_copy_text {
                            Some(f) => inp.edit.selected_with_pills(|id| f(id)),
                            None => inp.edit.selected().to_owned(),
                        };
                        if !plain.is_empty() {
                            self.drop_text(plain, Some((x, y)));
                        }
                    }
                    true
                }
                ActiveSource::Selectable { revision, plain, .. } => {
                    if !plain.is_empty()
                        && self.in_viewport(x, y)
                        && self.selectable_drag_source_valid(&source_path, revision)
                    {
                        let resolved = self.text_drag_drop_target_at(x, y, None).or(target);
                        if let Some(drop_caret) = resolved {
                            self.frame.queue.push(Action::TextDrag(Box::new(TextDragDrop {
                                source_path,
                                target_path: drop_caret.path,
                                source_range: (0, 0),
                                drop_offset: drop_caret.byte,
                                copy: true,
                                source_read_only: true,
                                plain_text: Some(plain),
                            })));
                        } else if self.has_explicit_text_drop_at(x, y) {
                            self.drop_text(plain, Some((x, y)));
                        }
                    }
                    true
                }
            },
        }
    }

    fn active_text_drag_cursor(&self) -> Option<crate::el::Cursor> {
        let TextDragPhase::Active { source, target, .. } = &self.edit.text_drag.phase else {
            return None;
        };
        let read_only = match source {
            ActiveSource::Input { read_only, .. } => *read_only,
            ActiveSource::Selectable { .. } => true,
        };
        if target.is_some() && (read_only || self.text_drag_copy_modifier()) {
            Some(crate::el::Cursor::Copy)
        } else {
            Some(crate::el::Cursor::Default)
        }
    }

    /// Cursor shape override for an active text selection drag or when hovering over a draggable
    /// non-empty selection in `text_input` node `i`.
    #[doc(hidden)] pub fn input_selection_drag_cursor(
        &self,
        i: usize,
        x: f32,
        y: f32,
    ) -> Option<crate::el::Cursor> {
        if let Some(c) = self.active_text_drag_cursor() {
            return Some(c);
        }
        if !self.edit.input_click.captured()
            && !self.kbd.held_mods.shift
            && !self.is_additive_multi_caret_down(i, false)
            && self.point_in_input_selection(i, x, y).is_some()
        {
            return Some(crate::el::Cursor::Default);
        }
        None
    }

    /// Cursor shape override for an active read-only text selection drag or when hovering over a
    /// draggable non-empty selection in `El::selectable` node `i`.
    #[doc(hidden)] pub fn selectable_selection_drag_cursor(
        &self,
        i: usize,
        x: f32,
        y: f32,
    ) -> Option<crate::el::Cursor> {
        if self.edit.text_drag.is_active_selectable() {
            return self.active_text_drag_cursor();
        }
        if !self.edit.text_drag.is_engaged() {
            return self.selectable_hover_drag_cursor(i, x, y);
        }
        None
    }

    /// Active live drop-caret `(path, byte)` for headless tests.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn text_drag_drop_caret(&self) -> Option<(&str, usize)> {
        self.edit.text_drag.drop_caret().map(|c| (c.path.as_str(), c.byte))
    }
}
