//! Read-only selectable text (`El::selectable` / `El::selection_group`) hit-testing, arming,
//! payload extraction, and click-to-collapse helpers for [`super::TextDragState`].

use super::super::selectable::{Unit, phase};
use super::{RuntimeCore, ViewDriver};

fn cap_selectable_drag_content(
    mut plain: String,
    html: Option<String>,
    cap: usize,
) -> Option<(String, Option<String>)> {
    if plain.len() > cap {
        let end = plain.floor_char_boundary(cap);
        plain.truncate(end);
    }
    if plain.is_empty() {
        return None;
    }
    let html = html.filter(|h| !h.is_empty() && h.len() <= cap);
    Some((plain, html))
}

impl RuntimeCore {
    /// Whether primary press target `primary` owns a conflicting drag, window gesture, textbox, or
    /// disabled/exiting state that must handle the press instead of dragging a read-only selection.
    pub(super) fn selectable_drag_blocked(&self, primary: Option<usize>) -> bool {
        let Some(t) = primary else { return true };
        let Some(n) = self.tree.get_node(t) else { return true };
        let h = &n.handlers;
        self.node_disabled(t)
            || !self.allowed(t)
            || self.subtree_exiting(t)
            || self.bare_drag_region(t)
            || self.bare_resize_edge(t).is_some()
            || self.textbox_input(t).is_some()
            || h.on_drag.is_some()
            || h.drag_out.is_some()
            || h.app_drag.is_some()
            || h.pointer_lock.is_some()
    }

    /// Whether window point `(x, y)` lies inside one of the rendered selection boxes of an active,
    /// non-empty, non-secure read-only selection covering node `i`.
    pub(super) fn point_in_selectable_selection(&self, i: usize, x: f32, y: f32) -> bool {
        if !self.pointer.text_drag_and_drop
            || !matches!(
                self.edit.selectable.phase,
                phase::Phase::Placed(_) | phase::Phase::Keyboard(_)
            )
        {
            return false;
        }
        let Some(n) = self.tree.get_node(i) else { return false };
        let Some(spec) = n.text() else { return false };
        if spec.redacted
            || spec.cold.no_drag_selection
            || !self.is_selectable(i)
            || self.node_disabled(i)
            || !self.allowed(i)
            || self.subtree_exiting(i)
            || self.tree.node_is_secure(i)
        {
            return false;
        }
        let ranges = self.selection_ranges_impl();
        if ranges.iter().any(|&(j, _, _)| self.tree.node_is_secure(j)) {
            return false;
        }
        let Some(&(_, a, b)) = ranges.iter().find(|r| r.0 == i) else { return false };
        if a >= b {
            return false;
        }
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        let (rect, ux, uy) = self.unturned_box_and_point(i, x, y);
        if !ux.is_finite() || !uy.is_finite() {
            return false;
        }
        let ins = self.node_inset(n);
        if let Some(pt) = spec.positioned() {
            let len = pt.len();
            let (a, b) = (a.min(len), b.min(len));
            if a >= b {
                return false;
            }
            let tf = super::super::positioned::PositionedTransform::from_window_box(ins, pt, rect, z);
            let Some([sx, sy]) = tf.to_source(ux, uy) else { return false };
            let mut hit = false;
            pt.for_each_range_box(a, b, |r| {
                if !hit
                    && r[2] > 0.0
                    && r[3] > 0.0
                    && sx >= r[0]
                    && sx <= r[0] + r[2]
                    && sy >= r[1]
                    && sy <= r[1] + r[3]
                {
                    hit = true;
                }
            });
            return hit;
        }
        let Some(laid) = n.text_layout() else { return false };
        let flow = laid.view();
        let len = spec.display_str(None).len();
        let (a, b) = (a.min(len), b.min(len));
        if a >= b {
            return false;
        }
        let (da, db) = n.elided.map_or((a, b), |e| e.range(a, b));
        if da >= db {
            return false;
        }
        let s = self.env.scale;
        let [ox, oy] = super::super::links::origin(ins, spec, flow, rect, s, z);
        let px = s / z;
        if !(px > 0.0 && px.is_finite() && ox.is_finite() && oy.is_finite()) {
            return false;
        }
        let (lx, ly) = ((ux - ox) * px, (uy - oy) * px);
        flow.range_boxes(da, db, true).into_iter().any(|(bb, _)| {
            bb.x1 > bb.x0
                && bb.y1 > bb.y0
                && lx >= bb.x0
                && lx <= bb.x1
                && ly >= bb.y0
                && ly <= bb.y1
        })
    }

    /// Attempts to arm a pending copy-only text drag for an unmodified single non-touch primary
    /// press at `down` on selectable text node `i`. Returns `true` when the press landed inside an
    /// active non-empty selection and the selection should stay intact until drag threshold travel
    /// or plain-click release.
    #[doc(hidden)] pub fn try_arm_selectable_text_drag(
        &mut self,
        i: usize,
        primary: Option<usize>,
        down: (f32, f32),
        on_link: bool,
        wait_slop: bool,
    ) -> bool {
        if !self.pointer.text_drag_and_drop
            || self.edit.selectable.shift
            || !self.kbd.held_mods.is_empty()
            || self.selectable_drag_blocked(primary)
            || self.tree.get_node(i).and_then(|n| n.text()).is_some_and(|t| t.cold.no_drag_selection)
        {
            return false;
        }
        self.fill_text_near_node(i);
        if !self.point_in_selectable_selection(i, down.0, down.1) {
            return false;
        }
        let Some(n) = self.tree.get_node(i) else { return false };
        let primary_threshold = primary
            .and_then(|t| self.tree.get_node(t))
            .and_then(|pn| pn.handlers.drag_threshold);
        let threshold = primary_threshold
            .or(n.handlers.drag_threshold)
            .unwrap_or(crate::drag_out::DRAG_THRESHOLD);
        let path = n.path.to_string();
        let revision = self.edit.selectable.revision;
        self.edit
            .text_drag
            .arm_selectable(path, down, threshold, revision, on_link, wait_slop);
        true
    }

    /// Whether the read-only selection referenced by a pending or active drag is still unchanged,
    /// non-empty, live, allowed, selectable, and non-secure.
    pub(super) fn selectable_drag_source_valid(&self, source_path: &str, revision: u64) -> bool {
        self.pointer.text_drag_and_drop
            && self.edit.selectable.revision == revision
            && matches!(
                self.edit.selectable.phase,
                phase::Phase::Placed(_) | phase::Phase::Keyboard(_)
            )
            && self.has_nonempty_selection()
            && self.live_index(source_path).is_some_and(|si| {
                self.is_selectable(si)
                    && self.tree.node(si).text().is_some_and(|t| !t.cold.no_drag_selection)
                    && !self.node_disabled(si)
                    && self.allowed(si)
                    && !self.tree.node_is_secure(si)
            })
    }

    /// Extracts `(plain_text, optional_html)` for the active read-only selection when crossing the
    /// drag threshold. Plain text exceeding [`crate::drag_out::MAX_CUSTOM_DATA_BYTES`] is truncated
    /// to a UTF-8 character boundary; `text/html` exceeding that cap is dropped rather than
    /// truncated mid-tag. Returns `None` if invalid, secure, or empty after capping.
    pub(super) fn extract_selectable_drag_content(
        &self,
        app: &dyn ViewDriver,
        source_path: &str,
        revision: u64,
    ) -> Option<(String, Option<String>)> {
        if !self.selectable_drag_source_valid(source_path, revision) {
            return None;
        }
        let ranges = self.selection_ranges_impl();
        if ranges.iter().any(|&(j, _, _)| self.tree.node_is_secure(j)) {
            return None;
        }
        let cap = crate::drag_out::MAX_CUSTOM_DATA_BYTES;
        let mounted_bytes = ranges
            .iter()
            .try_fold(0usize, |acc, &(_, a, b)| acc.checked_add(b.saturating_sub(a)));
        let has_provider = ranges
            .first()
            .zip(ranges.last())
            .is_some_and(|(&(first, ..), &(last, ..))| {
                self.tree.selection_copy_provider(first, last).is_some()
            });
        let (plain, html) = if !self.is_host_selection()
            && !self.selection_spans_unmounted()
            && !has_provider
            && mounted_bytes.is_none_or(|n| n > cap)
        {
            if let Some(vdoc) = self.try_virtual_document_copy() {
                (vdoc, None)
            } else {
                let (drawn, capped) = self.join_mounted_ranges(&ranges, cap, |_, _, _| {});
                // Skip serializing oversized HTML only to discard it below.
                let html = if capped || drawn.is_empty() { None } else { self.copy_html() };
                (drawn, html)
            }
        } else {
            self.copy_content(app)?
        };
        cap_selectable_drag_content(plain, html, cap)
    }

    /// Nearest ancestor covering both `n0` and `n1` that carries `El::selection_drag_image`.
    fn selection_drag_image_provider(&self, n0: usize, n1: usize) -> Option<usize> {
        std::iter::successors(Some(n0), |&p| self.tree.parent_of(p)).find(|&p| {
            self.tree
                .node(p)
                .handlers
                .get()
                .is_some_and(|h| h.selection_drag_image.is_some())
                && self.tree.contains_descendant(p, n1)
        })
    }

    /// Evaluates the nearest enclosing `El::selection_drag_image` hook for the active read-only
    /// selection when OS drag-out is enabled. Returns `None` when no hook applies, on secure or
    /// redacted text, or when the hook returns `None` (keeping the default element snapshot).
    #[inline(never)]
    pub(super) fn resolve_selectable_drag_image(
        &self,
        app: &dyn ViewDriver,
        source_path: &str,
    ) -> Option<crate::drag_out::DragImage> {
        if !self.pointer.os_drag {
            return None;
        }
        let si = self.live_index(source_path)?;
        let ranges = self.selection_ranges_impl();
        if ranges.iter().any(|&(j, _, _)| {
            self.tree.node_is_secure(j)
                || self.tree.node(j).text().is_some_and(|t| t.redacted)
        }) {
            return None;
        }
        let (n0, n1) = if self.is_host_selection() {
            let g = self.group_of(si).unwrap_or(si);
            (g, g)
        } else if self.selection_spans_unmounted() {
            use super::super::selectable::virtual_selection::EndRef;
            let node_for = |e: EndRef| match e {
                EndRef::Mounted(i) => Some(i),
                EndRef::Offscreen(vi, ti) => {
                    self.selection_live(&self.offscreen_text(vi, ti).list_path)
                }
            };
            self.selection_holder_end()
                .and_then(|h| Some((node_for(h)?, node_for(self.focus_holder_end(h)?)?)))
                .unwrap_or_else(|| {
                    let g = self.group_of(si).unwrap_or(si);
                    (g, g)
                })
        } else {
            let (&(first, ..), &(last, ..)) = (ranges.first()?, ranges.last()?);
            (first, last)
        };
        let p = self.selection_drag_image_provider(n0, n1)?;
        let hook = self
            .tree
            .node(p)
            .handlers
            .get()
            .and_then(|h| h.selection_drag_image.clone())?;
        let sel = self.selection(app)?;
        hook(app.states_ref(), &sel)
    }

    /// Evaluates the nearest enclosing `El::selection_drag_image` hook for a `text_input`
    /// selection drag when OS drag-out is enabled.
    #[inline(never)]
    pub(super) fn resolve_input_drag_image(
        &self,
        app: &dyn ViewDriver,
        source_path: &str,
    ) -> Option<crate::drag_out::DragImage> {
        if !self.pointer.os_drag {
            return None;
        }
        let si = self.live_index(source_path)?;
        let n = self.tree.node(si);
        let inp = n.input.as_deref()?;
        if self.node_disabled(si)
            || inp.edit.is_secure()
            || self.tree.node_is_secure(si)
            || n.text().is_some_and(|t| t.redacted)
        {
            return None;
        }
        let p = self.selection_drag_image_provider(si, si)?;
        let hook = self
            .tree
            .node(p)
            .handlers
            .get()
            .and_then(|h| h.selection_drag_image.clone())?;
        let (a, b) = inp.edit.range();
        if a >= b {
            return None;
        }
        let plain = match &inp.pill_copy_text {
            Some(f) => inp.edit.selected_with_pills(|id| f(id)),
            None => inp.edit.selected().to_owned(),
        };
        if plain.is_empty() {
            return None;
        }
        let len = inp.edit.text.len();
        let content = inp.edit.text.get(a..b).unwrap_or_default().to_owned();
        let piece = crate::runtime::selectable::SelectedText {
            path: n.path.to_string(),
            key: n.key.as_deref().map(str::to_owned),
            range: a..b,
            len,
            whole: len > 0 && a == 0 && b >= len,
            text: plain.clone(),
            content,
        };
        let sel = crate::runtime::selectable::TextSelection {
            texts: vec![piece],
            text: plain,
            backward: inp.edit.focus < inp.edit.anchor,
            truncated: false,
        };
        hook(app.states_ref(), &sel)
    }

    /// Collapses or clears the selection for a pending read-only text drag that released below the
    /// drag threshold (or yielded empty drag content).
    pub(super) fn collapse_pending_selectable_drag(
        &mut self,
        source_path: &str,
        down: (f32, f32),
        release: (f32, f32),
        on_link: bool,
        wait_slop: bool,
    ) {
        let target = self.live(source_path).filter(|&i| self.is_selectable(i));
        if let Some(i) = target {
            self.ensure_text_layout(i);
        }
        if let Some(i) = target
            && let Some(at) = self
                .text_index_at(i, release.0, release.1)
                .or_else(|| self.text_index_at(i, down.0, down.1))
        {
            let path = self.tree.node(i).path.to_string();
            let content = self.content_of(i).to_owned();
            if on_link || wait_slop {
                self.select_step(phase::Event::Arm {
                    path,
                    content,
                    at,
                    arm: phase::Arm::HeldSlop,
                });
            } else {
                let origin = self.unit_in(i, at, Unit::Char);
                self.select_step(phase::Event::Press {
                    path,
                    content,
                    unit: Unit::Char,
                    origin,
                });
            }
        } else {
            self.clear_text_selection_impl();
        }
    }

    /// Hover arrow cursor override when hovering an unmodified pointer over a draggable read-only
    /// selection without an explicit non-auto cursor on node `i`.
    pub(super) fn selectable_hover_drag_cursor(
        &self,
        i: usize,
        x: f32,
        y: f32,
    ) -> Option<crate::el::Cursor> {
        let n = self.tree.get_node(i)?;
        let auto_or_none = n.handlers.cursor.is_none()
            || n.text()
                .is_some_and(|t| t.flags.has(crate::el::TextFlags::SELECTABLE_CURSOR));
        if auto_or_none
            && !self.pointer.press.is_held()
            && !self.edit.selectable.shift
            && self.kbd.held_mods.is_empty()
            && self.point_in_selectable_selection(i, x, y)
            && !self.selectable_drag_blocked(self.primary_target(x, y))
        {
            Some(crate::el::Cursor::Default)
        } else {
            None
        }
    }
}
