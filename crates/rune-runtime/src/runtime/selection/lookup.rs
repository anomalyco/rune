//! Word-at-point extraction for native macOS Look Up (three-finger tap, force click, `Ctrl+Cmd+D`).
//!
//! Resolves the topmost visible, non-redacted text leaf or non-secure `text_input` under a
//! logical view point `(x, y)`, segments the hit word with UAX #29 word boundaries
//! (`selectable::unit_at`), and returns the word string, baseline origin in view points, and
//! effective font size.

use super::selectable::Unit;
use super::*;

/// A visible, non-redacted word under a logical view point, ready for macOS Look Up.
#[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-helpers"))), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct LookupWord {
    /// Non-empty word slice containing at least one Unicode alphanumeric character.
    #[doc(hidden)] pub word: String,
    /// Baseline origin `[x, y]` of the word's first character in view points (top-down).
    #[doc(hidden)] pub baseline_origin: [f32; 2],
    /// Effective font size in view points.
    #[doc(hidden)] pub font_size: f32,
}

/// Whether `word` is lookup-worthy: non-empty and containing at least one Unicode alphanumeric
/// character (excluding pure whitespace and standalone punctuation).
#[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub fn is_lookup_word(word: &str) -> bool {
    !word.is_empty() && word.chars().any(char::is_alphanumeric)
}

/// Previous UTF-8 character boundary before `drawn_byte` in the laid-out string, skipping
/// synthetic ellipsis bytes inserted by truncation.
#[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-helpers"))), allow(dead_code))]
fn prev_drawn_byte(n: &Node, spec: &TextSpec, drawn_byte: usize) -> Option<usize> {
    if drawn_byte == 0 {
        return None;
    }
    if let Some(inp) = n.input.as_deref() {
        let text = spec.display_str(Some(inp));
        let clamped = drawn_byte.min(text.len());
        return (clamped > 0).then(|| text.floor_char_boundary(clamped - 1));
    }
    let text = spec.content_str();
    if let Some(elided) = n.elided {
        if drawn_byte <= elided.head {
            let clamped = drawn_byte.min(text.len());
            return (clamped > 0).then(|| text.floor_char_boundary(clamped - 1));
        }
        if drawn_byte <= elided.after() {
            return None;
        }
        let content_byte = elided.content(drawn_byte).min(text.len());
        if content_byte <= elided.tail {
            return None;
        }
        let prev_content = text.floor_char_boundary(content_byte - 1);
        return (prev_content >= elided.tail)
            .then(|| elided.after() + (prev_content - elided.tail));
    }
    let clamped = drawn_byte.min(text.len());
    (clamped > 0).then(|| text.floor_char_boundary(clamped - 1))
}

/// Resolves the lookup-worthy word at `drawn_byte`, returning
/// `(word, drawn_start, drawn_end, style_content_byte)`.
#[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-helpers"))), allow(dead_code))]
fn resolve_drawn_word(
    n: &Node,
    spec: &TextSpec,
    drawn_byte: usize,
) -> Option<(String, usize, usize, usize)> {
    if let Some(inp) = n.input.as_deref() {
        let text = spec.display_str(Some(inp));
        if text.is_empty() || drawn_byte >= text.len() {
            return None;
        }
        let (a, b) = selectable::unit_at(text, drawn_byte, Unit::Word);
        let slice = text.get(a..b)?;
        if !is_lookup_word(slice) {
            return None;
        }
        Some((slice.to_owned(), a, b, a))
    } else if let Some(elided) = n.elided {
        // Skip Look Up on the truncation ellipsis itself.
        if drawn_byte >= elided.head && drawn_byte < elided.after() {
            return None;
        }
        let text = spec.content_str();
        if text.is_empty() {
            return None;
        }
        let content_byte = elided.content(drawn_byte);
        if content_byte >= text.len() {
            return None;
        }
        let mut range = selectable::unit_at(text, content_byte, Unit::Word);
        if !spec.cold.uncopied.is_empty() {
            range = selectable::trim_uncopied_in(text, &spec.cold.uncopied, range);
        }
        let (a, b) = range;
        // If elision cut through this word, keep only the visible portion.
        let (va, vb) = if b <= elided.head || a >= elided.tail {
            (a, b)
        } else if content_byte < elided.head {
            (a, b.min(elided.head))
        } else {
            (a.max(elided.tail), b)
        };
        let slice = text.get(va..vb)?;
        if !is_lookup_word(slice) {
            return None;
        }
        let (da, db) = elided.mark(va, vb, false);
        if da >= db {
            return None;
        }
        Some((slice.to_owned(), da, db, va))
    } else {
        let text = spec.content_str();
        if text.is_empty() || drawn_byte >= text.len() {
            return None;
        }
        let mut range = selectable::unit_at(text, drawn_byte, Unit::Word);
        if !spec.cold.uncopied.is_empty() {
            range = selectable::trim_uncopied_in(text, &spec.cold.uncopied, range);
        }
        let (a, b) = range;
        let slice = text.get(a..b)?;
        if !is_lookup_word(slice) {
            return None;
        }
        Some((slice.to_owned(), a, b, a))
    }
}

impl RuntimeCore {
    /// Returns the visible, non-redacted word under logical view point `(x, y)` (top-down points)
    /// along with its baseline origin in view points and effective font size.
    ///
    /// Searches in reverse paint order (topmost first), respecting clips, opacity, `El::inert`,
    /// active modals, and opaque occluders. Never extracts text from `secure`/`redacted` text
    /// leaves, `secure` `text_input` fields (whether masked or `revealed(true)`), or descendants
    /// of a secure ancestor.
    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn word_at_point(&self, x: f32, y: f32) -> Option<LookupWord> {
        if !x.is_finite() || !y.is_finite() || !self.in_viewport(x, y) {
            return None;
        }
        use std::ops::ControlFlow;
        let order = self.paint.layer_paint_order();
        let step = |i: usize| -> ControlFlow<Option<LookupWord>> {
            if self.paint.drawn.get(i).is_none()
                || self.subtree_exiting(i)
                || self.subtree_unmounted(i)
                || !self.allowed(i)
            {
                return ControlFlow::Continue(());
            }
            let Some(opacity) = self
                .paint
                .inh_scratch
                .get(i)
                .map(|h| h.opacity)
                .filter(|&o| o > 0.001)
            else {
                return ControlFlow::Continue(());
            };
            if !self.node_contains(i, x, y) {
                return ControlFlow::Continue(());
            }
            // Security: never leak text from a secure/redacted node or subtree, and never
            // fall through a secure element to text painted behind it.
            if self.node_or_ancestor_is_secure(i) {
                return ControlFlow::Break(None);
            }
            let node = self.tree.node(i);
            if node.text().is_some()
                && !self.is_text_hidden(i)
                && let Some(found) = self.word_in_text_node(i, x, y)
            {
                return ControlFlow::Break(Some(found));
            }
            // An opaque painted surface occludes text underneath it.
            if node.vis.fill.a * opacity >= 0.99 {
                return ControlFlow::Break(None);
            }
            ControlFlow::Continue(())
        };
        let found = if order.is_empty() {
            self.tree.root_slot().and_then(|root| {
                crate::runtime::selectable::virtual_selection::order::for_each_rev_preorder(
                    &self.tree,
                    root,
                    step,
                )
            })
        } else {
            order.iter().rev().find_map(|&raw| step(raw as usize).break_value())
        };
        found.flatten()
    }

    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn node_or_ancestor_is_secure(&self, i: usize) -> bool {
        std::iter::successors(Some(i), |&p| self.tree.node(p).parent())
            .any(|k| self.tree.node(k).is_secure())
    }

    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn map_unturned_point(&self, i: usize, pt: [f32; 2]) -> [f32; 2] {
        if !self.paint.turn_scratch.is_empty()
            && let Some(t) = self.turn_of(i)
        {
            let s = self.env.scale;
            let b = t.bbox([pt[0] * s, pt[1] * s, pt[0] * s, pt[1] * s]);
            return [b[0] / s, b[1] / s];
        }
        pt
    }

    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn word_in_text_node(&self, i: usize, x: f32, y: f32) -> Option<LookupWord> {
        let n = self.tree.node(i);
        let spec = n.text()?;
        if n.is_secure() || spec.redacted {
            return None;
        }
        let valid = self.tree.built && self.paint.drawn.len() == self.tree.nodes.len();
        let (rect, ux, uy) = if valid {
            self.unturned_box_and_point(i, x, y)
        } else {
            (self.node_target(i), x, y)
        };
        if !ux.is_finite() || !uy.is_finite() {
            return None;
        }
        let z = if valid {
            self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4)
        } else {
            1.0
        };

        if let Some(pt) = spec.positioned() {
            return self.word_in_positioned_text(i, n, pt, rect, ux, uy, z);
        }

        let flow = n.text_layout()?.view();
        let s = self.env.scale;
        let px = s / z;
        if !(px > 0.0 && px.is_finite()) {
            return None;
        }
        let [mut ox, oy] = links::origin(self.node_inset(n), spec, flow, rect, s, z);
        if let Some(inp) = n.input.as_deref() {
            if inp.edit.is_secure() || inp.edit.text.is_empty() {
                return None;
            }
            if inp.single_line {
                ox -= self.edit.single_line_scroll(&n.path) * z;
            }
        }
        if !(ox.is_finite() && oy.is_finite()) {
            return None;
        }

        let fx = (ux - ox) * px;
        let fy = (uy - oy) * px;
        let hit = flow.hit(fx, fy);
        let primary = hit.before.unwrap_or(hit.index);
        let secondary = if hit.before.is_some() {
            (hit.before != Some(hit.index)).then_some(hit.index)
        } else {
            prev_drawn_byte(n, spec, primary)
        };

        // Check strict half-open glyph bounds `[x0, x1) x [y0, y1)` so clicks inside whitespace
        // or punctuation gaps never snap to a neighboring word, while clicks on the right half of
        // a word's final cluster still resolve that word via `secondary`.
        let (word, style_byte, bb, baseline) = [Some(primary), secondary]
            .into_iter()
            .flatten()
            .find_map(|drawn_byte| {
                let (word, da, db, style_byte) = resolve_drawn_word(n, spec, drawn_byte)?;
                let (bb, baseline) =
                    flow.range_boxes(da, db, false).into_iter().find(|(bb, _)| {
                        fx >= bb.x0
                            && fx < bb.x1
                            && fy >= bb.y0
                            && fy < bb.y1
                    })?;
                Some((word, style_byte, bb, baseline))
            })?;

        let bx = ox + bb.x0 / px;
        let by = oy + baseline / px;
        let baseline_origin = self.map_unturned_point(i, [bx, by]);
        let span_size = spec
            .spans
            .iter()
            .rev()
            .find(|sp| {
                (sp.start as usize) <= style_byte
                    && style_byte < (sp.end as usize)
                    && sp.size.is_some()
            })
            .and_then(|sp| sp.size);
        let font_size = (span_size.unwrap_or(spec.style.size) * z).max(1.0);
        if !baseline_origin[0].is_finite()
            || !baseline_origin[1].is_finite()
            || !font_size.is_finite()
        {
            return None;
        }
        Some(LookupWord { word, baseline_origin, font_size })
    }

    #[cfg_attr(not(any(target_os = "macos", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    fn word_in_positioned_text(
        &self,
        i: usize,
        n: &Node,
        pt: &crate::text::PositionedText,
        rect: [f32; 4],
        ux: f32,
        uy: f32,
        z: f32,
    ) -> Option<LookupWord> {
        let tf = super::positioned::PositionedTransform::from_window_box(self.node_inset(n), pt, rect, z);
        let [sx, sy] = tf.to_source(ux, uy)?;
        let (caret, cluster) = pt.hit(sx, sy);
        let text = pt.text();
        if text.is_empty() {
            return None;
        }
        let byte = cluster.unwrap_or(caret);
        if byte >= text.len() {
            return None;
        }
        let mut range = selectable::unit_at(text, byte, Unit::Word);
        if let Some(t) = n.text()
            && !t.cold.uncopied.is_empty()
        {
            range = selectable::trim_uncopied_in(text, &t.cold.uncopied, range);
        }
        let (a, b) = range;
        let slice = text.get(a..b)?;
        if !is_lookup_word(slice) {
            return None;
        }
        let mut matched: Option<[f32; 4]> = None;
        pt.for_each_range_box(a, b, |r| {
            if matched.is_some() {
                return;
            }
            let box_rect = tf.rect_x0y0x1y1(r);
            if ux >= box_rect[0]
                && ux < box_rect[2]
                && uy >= box_rect[1]
                && uy < box_rect[3]
            {
                matched = Some(box_rect);
            }
        });
        let box_rect = matched?;
        let height = (box_rect[3] - box_rect[1]).max(1.0);
        let baseline_origin = self.map_unturned_point(i, [box_rect[0], box_rect[1] + height * 0.8]);
        if !baseline_origin[0].is_finite()
            || !baseline_origin[1].is_finite()
            || !height.is_finite()
        {
            return None;
        }
        Some(LookupWord {
            word: slice.to_owned(),
            baseline_origin,
            font_size: height,
        })
    }
}
