//! Resolve the platform cursor from hit testing, capture, and control state.

use super::*;

impl RuntimeCore {
    /// The element the pointer's shape is read from: the pressed or long-press-dragged one while
    /// a gesture holds the pointer (the text that holds the selection while a drag selects), else
    /// the one under (`x`, `y`), or the held hover while moving layout holds it.
    fn cursor_origin(&self, x: f32, y: f32) -> Option<usize> {
        if self.edit.selectable.phase.dragging() {
            return self.selection_holder();
        }
        match self
            .pointer
            .press
            .path()
            .or_else(|| self.pointer.long_press.active_drag_path())
        {
            Some(p) => self.live_index(p).filter(|&i| self.allowed(i)),
            // Moving layout holds hover: the cursor stays with what the pointer was over.
            None => self
                .held_hover()
                .flatten()
                .or_else(|| self.cursor_target(x, y)),
        }
    }

    /// The path of the element [`Self::cursor`] reads the shape from, for the tree dump. `None`
    /// while the pointer is outside the window, over no element, or panning an autoscroll.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn cursor_path(&self) -> Option<&str> {
        if self.pointer.cursor_override.is_some() {
            return None;
        }
        let (x, y) = self.pointer.pos.filter(|&(x, y)| self.in_viewport(x, y))?;
        if self.autoscroll_cursor().is_some() {
            return None;
        }
        self.cursor_origin(x, y)
            .map(|i| self.tree.node(i).path.as_str())
    }

    /// Resolves the cursor shape at view point `(x, y)`, returning the node that owns the
    /// resolved cursor and, for inline text links, the hit link index.
    #[doc(hidden)] pub fn resolve_cursor_at(
        &self,
        x: f32,
        y: f32,
    ) -> (crate::el::Cursor, Option<usize>, Option<usize>) {
        // An element on its way out has no cursor: `Cursor::Hidden` ends when it's removed.
        // Selectable text and hoverable hit targets keep their own cursor inside a pressable or
        // draggable ancestor.
        let Some(mut i) = self.cursor_origin(x, y) else {
            return (crate::el::Cursor::Default, None, None);
        };
        if self.edit.text_drag.is_active_selectable()
            && let Some(dc) = self.selectable_selection_drag_cursor(i, x, y)
        {
            return (dc, Some(i), None);
        }
        if self.explicit_cursor(i).is_none()
            && !self.tree.node(i).is_delegated_text_provider()
            && (self.tree.node(i).input.is_some() || self.tree.node(i).role() == "textbox")
            && !self.disabled_textbox(i)
        {
            let c = if let Some(dc) = self.input_selection_drag_cursor(i, x, y) {
                dc
            } else if self.input_pointer_cursor(i, x, y) {
                crate::el::Cursor::Pointer
            } else {
                crate::el::Cursor::Text
            };
            return (c, Some(i), None);
        }
        if (self.is_selectable(i) || self.tree.node(i).handlers.cursor.is_none())
            && !self.edit.selectable.phase.dragging()
            && let Some(link_idx) = self.link_at(i, x, y)
        {
            // The hand, unless the text names another shape for its links (`El::link_cursor`).
            let c = self.tree.node(i)
                .text()
                .and_then(|t| t.cold.link_cursor)
                .unwrap_or(crate::el::Cursor::Pointer);
            return (c, Some(i), Some(link_idx));
        }
        if self.is_selectable(i)
            && let Some(dc) = self.selectable_selection_drag_cursor(i, x, y)
        {
            return (dc, Some(i), None);
        }
        if self.explicit_cursor(i).is_none()
            && let Some(edge) = self.bare_resize_edge(i)
        {
            return (edge.cursor(), Some(i), None);
        }
        loop {
            if let Some(c) = self.explicit_cursor(i) {
                return (c, Some(i), None);
            }
            if self.is_disabled_control(i) {
                // An explicit cursor on an enclosing disabled control (such as `.cursor(..)` on a
                // disabled `TextInput` or `NumberField` wrapper) wins over `disabled_cursor` and
                // `press_cursor`'s default arrow without letting an enabled ancestor's cursor
                // (such as a canvas's `Crosshair`) bleed through.
                if let Some(c) = self.disabled_control_explicit_cursor(i) {
                    return (c, Some(i), None);
                }
                if !self.disabled_cursor_suppressed(i) {
                    if let Some(dc) = self.commit.defaults.disabled_cursor {
                        return (dc, Some(i), None);
                    }
                    if self.commit.defaults.press_cursor.is_some() {
                        return (crate::el::Cursor::Default, Some(i), None);
                    }
                }
            } else if let Some(pc) = self.commit.defaults.press_cursor {
                let disabled = self.tree.node(i).a11y.disabled || self.disabled_textbox(i);
                if disabled && !self.disabled_cursor_suppressed(i) {
                    return (crate::el::Cursor::Default, Some(i), None);
                }
                if !disabled
                    && (self.tree.node(i).handlers.on_press.is_some()
                        || self.tree.node(i).handlers.on_double_press.is_some())
                {
                    return (pc, Some(i), None);
                }
            }
            let Some(parent) = self.tree.node(i).parent() else {
                return (crate::el::Cursor::Default, None, None);
            };
            i = parent;
        }
    }

    /// The pointer shape the shell should show: an active programmatic override
    /// ([`Tx::set_cursor`](crate::Tx::set_cursor)) while the pointer is inside the window, else
    /// the pressed element's while a gesture holds the pointer, else the one under it in the
    /// current frame (the held hover while moving layout holds it), from the nearest ancestor that
    /// sets one. The arrow while the pointer is outside the window.
    pub fn cursor(&self) -> crate::el::Cursor {
        let in_view = self.pointer.pos.filter(|&(x, y)| self.in_viewport(x, y));
        if let Some(override_cursor) = self.pointer.cursor_override {
            return if in_view.is_some() || self.pointer.hook_pointer.is_some() {
                override_cursor
            } else {
                crate::el::Cursor::Default
            };
        }
        let Some((x, y)) = in_view else {
            return crate::el::Cursor::Default;
        };
        if let Some(pan) = self.autoscroll_cursor() {
            return pan;
        }
        self.resolve_cursor_at(x, y).0
    }

    /// Whether `n` carries an explicit [`crate::El::cursor`] (excluding the auto-assigned
    /// `TextFlags::SELECTABLE_CURSOR`) without registering its full box in `hit.hits`.
    #[inline]
    #[doc(hidden)] pub fn is_handlerless_explicit_cursor(n: &Node) -> bool {
        let Some(h) = n.handlers.get() else {
            return false;
        };
        if h.cursor.is_none()
            || n.text()
                .as_ref()
                .is_some_and(|t| t.flags.has(crate::el::TextFlags::SELECTABLE_CURSOR))
        {
            return false;
        }
        // Non-selectable linked text only pushes its link glyph boxes into `hit.hits`, leaving
        // the plain text around those links without a full-box hit rect.
        let link_only_hits = n.input.is_none()
            && n.text().as_ref().is_some_and(|t| {
                !t.selectable && t.cold.get().is_some_and(|c| !c.links.is_empty())
            });
        if link_only_hits {
            return true;
        }
        !(n.vis_flags.hit()
            || h.takes_hit()
            || (!n.is_delegated_text_provider() && (n.input.is_some() || n.role() == "textbox"))
            || n.window_drag() != crate::el::WindowDrag::None
            || n.focus.get().is_some_and(|f| f.enabled)
            || n.vis.cold.get().is_some_and(|c| c.image_menu.is_some()))
    }

    /// The explicit cursor set on node `i`, or implicit `Cursor::Text` from
    /// `TextFlags::SELECTABLE_CURSOR` while text selection is enabled.
    #[inline]
    #[doc(hidden)] pub fn explicit_cursor(&self, i: usize) -> Option<crate::el::Cursor> {
        let n = self.tree.node(i);
        let Some(c) = n.handlers.cursor else {
            let auto = n
                .text()
                .as_ref()
                .is_some_and(|t| t.flags.has(crate::el::TextFlags::SELECTABLE_CURSOR));
            return (auto && self.is_selectable(i)).then_some(crate::el::Cursor::Text);
        };
        if n.text()
            .is_some_and(|t| t.flags.has(crate::el::TextFlags::SELECTABLE_CURSOR))
            && !self.is_selectable(i)
        {
            return None;
        }
        Some(if n.flow() == crate::el::Flow::Rtl && n.vis.mirror_rtl {
            match c {
                crate::el::Cursor::ResizeNwse => crate::el::Cursor::ResizeNesw,
                crate::el::Cursor::ResizeNesw => crate::el::Cursor::ResizeNwse,
                other => other,
            }
        } else {
            c
        })
    }

    /// Whether node `i` is a control: has a control role, a press or drag handler, or a text field.
    #[inline]
    #[doc(hidden)] pub fn is_control(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        CONTROL_ROLES.binary_search(&n.role()).is_ok()
            || n.input.is_some()
            || n.handlers.get().is_some_and(|h| {
                h.on_press.is_some()
                    || h.on_double_press.is_some()
                    || h.on_drag.is_some()
                    || h.drag_out.is_some()
                    || h.app_drag.is_some()
            })
    }

    /// Whether node `i` is a disabled control (`El::disabled` or `El::aria_disabled`, directly or
    /// through a disabled ancestor, or a `role("textbox")` wrapper whose editors are all disabled).
    #[inline]
    #[doc(hidden)] pub fn is_disabled_control(&self, i: usize) -> bool {
        self.is_control(i) && (self.node_disabled(i) || self.disabled_textbox(i))
    }

    /// Whether node `i` or an ancestor opted out via [`El::no_disabled_cursor`].
    #[inline]
    #[doc(hidden)] pub fn disabled_cursor_suppressed(&self, i: usize) -> bool {
        std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .any(|k| self.tree.node(k).handlers.no_disabled_cursor)
    }

    /// Explicit cursor on disabled control `i` itself or on an enclosing disabled control
    /// (skipping non-control layout wrappers between them, never reading non-disabled ancestors).
    #[inline]
    #[doc(hidden)] pub fn disabled_control_explicit_cursor(
        &self,
        i: usize,
    ) -> Option<crate::el::Cursor> {
        std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .filter(|&p| p == i || self.is_disabled_control(p))
            .find_map(|p| self.explicit_cursor(p))
    }

    /// Whether node `i` is a disabled text input (itself or via a disabled ancestor), or a
    /// `role("textbox")` wrapper whose descendant text inputs are all disabled.
    #[doc(hidden)] pub fn disabled_textbox(&self, i: usize) -> bool {
        if self.node_disabled(i) {
            return true;
        }
        let n = self.tree.node(i);
        if n.input.is_some() || n.role() != "textbox" {
            return false;
        }
        let i_present = self.tree.is_present(i);
        let mut any = false;
        let mut cur = self.tree.walk_preorder_skip(i);
        cur.next();
        while let Some(j) = cur.next() {
            if i_present && self.tree.is_exiting(j) {
                cur.skip_subtree(j);
                continue;
            }
            if self.tree.node(j).input.is_some() {
                any = true;
                if !self.node_disabled(j) {
                    return false;
                }
            }
        }
        any
    }
}
