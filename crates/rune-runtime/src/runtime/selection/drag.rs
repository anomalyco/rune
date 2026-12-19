//! Text selection drag-and-drop for `text_input`: dragging selected text within the same field
//! (move or copy via `Alt` on macOS / `Ctrl` on Windows & Linux), dragging into another editable
//! text field, handing off to OS `drag_out` (`DragItem::text`) when leaving the window, and
//! inserting external text drags at the hovered caret offset.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

#[doc(hidden)] pub mod apply;

use super::click::{hit, unit_at};
use super::selectable::Unit;
use super::*;

/// Live drop-caret location shown over a target `text_input` during an in-window text selection
/// drag or an external OS text drag.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DropCaret {
    #[doc(hidden)] pub path: String,
    #[doc(hidden)] pub byte: usize,
    #[doc(hidden)] pub side: crate::text::Affinity,
}

/// Boxed payload for [`Action::TextDrag`]: commits an in-window text selection drop on the next
/// frame's action pass.
#[doc(hidden)] pub struct TextDragDrop {
    #[doc(hidden)] pub source_path: String,
    #[doc(hidden)] pub target_path: String,
    #[doc(hidden)] pub source_range: (usize, usize),
    #[doc(hidden)] pub drop_offset: usize,
    #[doc(hidden)] pub copy: bool,
    #[doc(hidden)] pub source_read_only: bool,
}

/// Source range remembered across an OS `drag_out` handoff from a non-read-only text field so
/// [`DragOutcome::Moved`](crate::DragOutcome::Moved) removes the moved selection cleanly.
struct PendingOsMove {
    #[doc(hidden)] pub path: String,
    range: (usize, usize),
    plain: String,
}

#[derive(Default)]
enum TextDragPhase {
    #[default]
    Idle,
    /// Primary press landed inside an existing non-empty selection; waiting for pointer travel
    /// past `threshold` to start dragging, or release to collapse the caret as a plain click.
    Pending {
        source_path: String,
        down: (f32, f32),
        threshold: f32,
        direct: bool,
        read_only: bool,
        selection: (usize, usize),
    },
    /// Active in-window text selection drag past `threshold`.
    Active {
        source_path: String,
        read_only: bool,
        selection: (usize, usize),
        target: Option<DropCaret>,
        outside_attempted: bool,
    },
}

/// Per-runtime state for in-window text selection drags and external text-drop carets.
#[derive(Default)]
#[doc(hidden)] pub struct TextDragState {
    phase: TextDragPhase,
    /// Live drop-caret tracked while an external OS text drag hovers an editable `text_input`.
    external_caret: Option<DropCaret>,
    /// Source metadata for an in-flight OS `drag_out` started from a writable text field.
    pending_os_move: Option<PendingOsMove>,
}

impl TextDragState {
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        matches!(self.phase, TextDragPhase::Active { .. })
    }

    #[inline]
    #[doc(hidden)] pub fn is_engaged(&self) -> bool {
        !matches!(self.phase, TextDragPhase::Idle)
    }

    /// The live drop-caret currently displayed (from either an active in-window text selection
    /// drag or a hovering external OS text drag).
    #[inline]
    #[doc(hidden)] pub fn drop_caret(&self) -> Option<&DropCaret> {
        match &self.phase {
            TextDragPhase::Active { target, .. } => target.as_ref(),
            _ => self.external_caret.as_ref(),
        }
    }

    /// Returns `(byte, affinity)` if `path` currently shows a live drop-caret.
    #[inline]
    #[doc(hidden)] pub fn drop_caret_for(&self, path: &str) -> Option<(usize, crate::text::Affinity)> {
        let caret = self.drop_caret()?;
        (caret.path == path).then_some((caret.byte, caret.side))
    }

    #[inline]
    #[doc(hidden)] pub fn set_external_caret(&mut self, caret: Option<DropCaret>) {
        self.external_caret = caret;
    }

    #[inline]
    fn source_path(&self) -> Option<&str> {
        match &self.phase {
            TextDragPhase::Pending { source_path, .. } | TextDragPhase::Active { source_path, .. } => {
                Some(source_path.as_str())
            }
            TextDragPhase::Idle => None,
        }
    }

    fn arm(
        &mut self,
        source_path: String,
        down: (f32, f32),
        threshold: f32,
        direct: bool,
        read_only: bool,
        selection: (usize, usize),
    ) {
        self.phase = TextDragPhase::Pending {
            source_path,
            down,
            threshold,
            direct,
            read_only,
            selection,
        };
    }

    /// Cancels any pending or active in-window text drag. Returns `true` if one was active or
    /// pending.
    #[doc(hidden)] pub fn cancel(&mut self) -> bool {
        let was = self.is_engaged();
        self.phase = TextDragPhase::Idle;
        was
    }

    /// Cancels any pending or active drag if focus moved away from its source field.
    #[doc(hidden)] pub fn on_focus_change(&mut self, focused: Option<&str>) {
        if self.source_path().is_some_and(|p| Some(p) != focused) {
            self.phase = TextDragPhase::Idle;
        }
    }

    fn take_os_move(&mut self, path: &str) -> Option<PendingOsMove> {
        if self.pending_os_move.as_ref().is_some_and(|p| p.path == path) {
            self.pending_os_move.take()
        } else {
            None
        }
    }
}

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
        let Some(n) = self.tree.nodes.get(i) else { return false };
        let Some(inp) = n.input.as_deref() else { return false };
        inp.accepts_text_drop
            && inp.access.is_some()
            && !self.subtree_exiting(i)
            && self.allowed(i)
            && !self.node_disabled(i)
            && !self.is_node_read_only(i)
    }

    /// Whether node `i` is a live, allowed, non-secure `text_input` with selection drag enabled.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn can_drag_selection_out(&self, i: usize) -> bool {
        if !self.pointer.text_drag_and_drop { return false; }
        let Some(n) = self.tree.nodes.get(i) else { return false };
        let Some(inp) = n.input.as_deref() else { return false };
        inp.drag_selection
            && !self.subtree_exiting(i)
            && self.allowed(i)
            && !self.node_disabled(i)
            && !inp.edit.is_secure()
            && !self.tree.node_is_secure(i)
    }

    /// Returns the non-empty primary selection `(a, b)` of focused non-secure `text_input` node `ji`
    /// when window point `(x, y)` lies strictly inside one of its rendered selection boxes.
    #[doc(hidden)] pub fn point_in_input_selection(&self, ji: usize, x: f32, y: f32) -> Option<(usize, usize)> {
        if !self.pointer.text_drag_and_drop { return None; }
        let n = self.tree.nodes.get(ji)?;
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
        let n = &self.tree.nodes[ji];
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
        let n = self.tree.nodes.get(ji)?;
        let inp = n.input.as_deref()?;
        let laid = n.text_layout()?;
        let [tx, ty] = self.input_text_point(ji, x, y)?;
        let h = hit(&inp.edit, laid.view(), tx, ty, self.env.scale, inp.single_line);
        let byte = unit_at(&inp.edit, h, Unit::Char).0;
        Some((byte, h.side))
    }

    /// Resolves the live drop-caret target under window point `(x, y)` for an active in-window
    /// text selection drag originating from `source_path` / `source_sel`. Returns `None` when
    /// hovering outside any editable field, over a read-only/disabled field, or back inside
    /// `source_sel` of `source_path`.
    fn text_drag_drop_target_at(
        &mut self,
        x: f32,
        y: f32,
        source_path: &str,
        source_sel: (usize, usize),
    ) -> Option<DropCaret> {
        let top = self.top_hit(x, y)?;
        let ji = self.textbox_input(top)?;
        if !self.can_drop_text_into_input(ji) {
            return None;
        }
        let (byte, side) = self.input_drop_caret_at(ji, x, y)?;
        let path = self.tree.nodes[ji].path.as_str();
        if path == source_path && byte >= source_sel.0 && byte <= source_sel.1 {
            return None;
        }
        Some(DropCaret { path: path.to_owned(), byte, side })
    }

    /// Advances a pending or active text selection drag on pointer movement to `(x, y)`.
    /// When `allow_start_and_handoff` is `false` (during a button release), pending presses stay
    /// pending for plain-click collapse and active drags never start a new OS drag-out.
    #[doc(hidden)] pub fn step_text_drag_move_impl(
        &mut self,
        x: f32,
        y: f32,
        allow_start_and_handoff: bool,
    ) {
        if let TextDragPhase::Pending {
            source_path,
            down,
            threshold,
            read_only,
            selection,
            ..
        } = &self.edit.text_drag.phase
        {
            if !allow_start_and_handoff || !crate::drag_out::past_threshold(*down, (x, y), *threshold) {
                return;
            }
            let (source_path, read_only, selection) = (source_path.clone(), *read_only, *selection);
            self.edit.input_click.clear_last();
            self.edit.text_drag.phase = TextDragPhase::Active {
                source_path,
                read_only,
                selection,
                target: None,
                outside_attempted: false,
            };
        }

        let (source_path, selection, outside_attempted) = match &self.edit.text_drag.phase {
            TextDragPhase::Active { source_path, selection, outside_attempted, .. } => {
                (source_path.clone(), *selection, *outside_attempted)
            }
            _ => return,
        };

        let source_valid = self.live_index(&source_path).is_some_and(|si| {
            !self.node_disabled(si)
                && self.tree.nodes[si]
                    .input
                    .as_deref()
                    .is_some_and(|inp| !inp.edit.is_secure() && !self.tree.node_is_secure(si))
        });
        if !source_valid {
            self.edit.text_drag.cancel();
            self.edit.input_click.clear();
            self.drop_press();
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
                self.handoff_text_drag_to_drag_out((x, y));
            }
            return;
        }

        let next_target = self.text_drag_drop_target_at(x, y, &source_path, selection);
        if let TextDragPhase::Active { target, outside_attempted: attempted, .. } =
            &mut self.edit.text_drag.phase
        {
            *attempted = false;
            *target = next_target;
        }
    }

    /// Hands an active in-window text selection drag off to an OS `drag_out` session carrying
    /// `DragItem::text(selected_text)` (plus `text/html` for rich fields, and `allow_move` when
    /// not read-only). Never starts on secure fields or when the host does not support OS drags.
    #[doc(hidden)] pub fn handoff_text_drag_to_drag_out_impl(&mut self, at: (f32, f32)) -> bool {
        if !self.pointer.os_drag || !self.pointer.text_drag_and_drop {
            return false;
        }
        let (source_path, read_only, selection) = match &self.edit.text_drag.phase {
            TextDragPhase::Active { source_path, read_only, selection, .. } => {
                (source_path.clone(), *read_only, *selection)
            }
            _ => return false,
        };
        let Some(si) = self.live_index(&source_path) else {
            return false;
        };
        let Some(inp) = self.tree.nodes[si].input.as_deref() else {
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
        let n = &self.tree.nodes[si];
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

        self.edit.text_drag.phase = TextDragPhase::Idle;
        self.edit.text_drag.pending_os_move = (!read_only).then(|| PendingOsMove {
            path: source_path.clone(),
            range: selection,
            plain,
        });
        self.edit.input_click.clear();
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
        true
    }

    /// Finishes a pending or active text selection drag on primary button release at `(x, y)`.
    /// Returns `true` when the release belonged to a text drag state (either collapsing a plain
    /// click inside the selection or committing/cancelling an active drag).
    #[doc(hidden)] pub fn finish_text_drag_on_release_impl(&mut self, x: f32, y: f32) -> bool {
        match std::mem::take(&mut self.edit.text_drag.phase) {
            TextDragPhase::Idle => false,
            TextDragPhase::Pending { source_path, direct, .. } => {
                let mods = self.kbd.held_mods;
                self.edit.caret_blink.activity();
                self.edit.input_click.push_down_step(source_path.clone(), 1, mods, direct, false);
                self.frame.queue.push(Action::Focus(source_path, x, y));
                true
            }
            TextDragPhase::Active { source_path, read_only, selection, target, .. } => {
                let copy = read_only || self.text_drag_copy_modifier();
                let resolved = if self.in_viewport(x, y) {
                    self.text_drag_drop_target_at(x, y, &source_path, selection).or(target)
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
                    })));
                } else if self.in_viewport(x, y)
                    && self.has_explicit_text_drop_at(x, y)
                    && let Some(si) = self.live_index(&source_path)
                    && let Some(inp) = self.tree.nodes[si].input.as_deref()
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
        if let TextDragPhase::Active { read_only, target, .. } = &self.edit.text_drag.phase {
            if target.is_some() && (*read_only || self.text_drag_copy_modifier()) {
                return Some(crate::el::Cursor::Copy);
            }
            return Some(crate::el::Cursor::Default);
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

    /// Active live drop-caret `(path, byte)` for headless tests.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn text_drag_drop_caret(&self) -> Option<(&str, usize)> {
        self.edit.text_drag.drop_caret().map(|c| (c.path.as_str(), c.byte))
    }
}
