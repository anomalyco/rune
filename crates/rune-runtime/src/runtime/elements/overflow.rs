//! On-demand layout overflow inspection ([`Runtime::overflow_warnings`](crate::Runtime::overflow_warnings),
//! [`Runtime::default_width_warnings`](crate::Runtime::default_width_warnings)) and opt-in
//! debug-build resize stderr logging (`RUNE_OVERFLOW_WARN=1`).
//!
//! Runs strictly on demand over the retained `Node` tree, Taffy `CompactStyle`s, and shaped
//! `TextLayout`s with zero per-frame state and zero `El`/`Node` struct-size overhead.

#![forbid(unsafe_code)]

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
use std::cell::RefCell;

use rune_layout::prelude::{CompactLength, Display, FlexDirection as TaffyFlexDirection};

use crate::text::TextFlow;

use super::super::{Node, RuntimeCore, is_elided_inline_child_tree};

/// Minimum horizontal overflow (in logical view points) reported by
/// [`Runtime::overflow_warnings`](crate::Runtime::overflow_warnings).
const OVERFLOW_THRESHOLD_PT: f32 = 1.0;

/// Maximum side length (in logical view points) of a small decorative mark (such as a badge dot)
/// exempt from [`OverflowKind::Escape`].
const MARK_MAX_PT: f32 = 8.0;

/// Parents at or narrower than this width (in logical view points) are treated as zero-width
/// anchor parents and skipped by [`OverflowKind::Escape`].
const ZERO_WIDTH_EPS_PT: f32 = 1e-3;

/// Implicit default width (in logical view points) of kit text fields checked by
/// [`Runtime::default_width_warnings`](crate::Runtime::default_width_warnings).
const DEFAULT_FIELD_WIDTH_PT: f32 = 280.0;

/// Minimum vertical-column content width (in logical view points; `2×` the 280 pt default) at
/// which [`Runtime::default_width_warnings`](crate::Runtime::default_width_warnings) reports a
/// 280 pt field outside an explicit `role="group"` field container.
const WIDE_COLUMN_MIN_PT: f32 = DEFAULT_FIELD_WIDTH_PT * 2.0;

/// Environment variable that enables debug-build stderr notices on viewport resize when set to
/// `"1"`, `"true"`, `"yes"`, or `"on"`.
#[cfg(debug_assertions)]
#[doc(hidden)] pub const OVERFLOW_WARN_ENV: &str = "RUNE_OVERFLOW_WARN";

/// Category of horizontal layout overflow reported by
/// [`Runtime::overflow_warnings`](crate::Runtime::overflow_warnings).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OverflowKind {
    /// A laid-out element extends horizontally past its parent's box by more than 1 pt.
    Escape,
    /// An unwrapped, untruncated, unclamped text element's shaped width exceeds its content box
    /// by more than 1 pt.
    UnwrappedText,
    /// A wrapped text element (including multi-line editable fields) contains a line or
    /// unbreakable word wider than its content box by more than 1 pt.
    UnbreakableWord,
}

/// One horizontal layout overflow diagnostic reported by
/// [`Runtime::overflow_warnings`](crate::Runtime::overflow_warnings) and emitted into headless
/// `--tree` `"warnings"`.
#[derive(Clone, Debug, PartialEq)]
pub struct OverflowWarning {
    /// Full element path (`ElementInfo::path`, for example `"settings/mcp/env-value-1"`).
    pub path: String,
    /// Which overflow condition triggered this warning.
    pub kind: OverflowKind,
    /// Horizontal overflow past the bounding box, in logical view points (`> 1.0`).
    pub overflow_pt: f32,
    /// Human-readable diagnostic message (for example
    /// `"overflow: settings/mcp/env-value-1 216.1pt past its parent"`).
    pub message: String,
}

/// Per-node propagation bitflags for the single-pass `overflow_warnings` walk.
const SKIP_SUBTREE: u8 = 1 << 0;
const SKIP_ESCAPE_DESCENDANTS: u8 = 1 << 1;
const ESCAPED_SUBTREE: u8 = 1 << 2;

#[inline]
fn rect_finite(r: [f32; 4]) -> bool {
    r[0].is_finite() && r[1].is_finite() && r[2].is_finite() && r[3].is_finite()
}

#[inline]
fn is_overlay_or_portal(n: &Node) -> bool {
    n.above.is_some()
        || n.handlers.get().is_some_and(|h| h.modal.is_some())
        || n.portal_meta().is_some()
}

#[inline]
fn clips_escape_descendants(n: &Node) -> bool {
    (n.scroll.is_some() && n.scroll_axes.x()) || (n.vis.clip.is_some() && n.vis.clip_axes.x())
}

#[inline]
fn is_default_field_width(width: rune_layout::Dimension) -> bool {
    let raw = width.into_raw();
    raw.tag() == CompactLength::LENGTH_TAG
        && raw.value().is_finite()
        && (raw.value() - DEFAULT_FIELD_WIDTH_PT).abs() <= 0.5
}

#[inline]
fn is_vertical_flex_column(style: &rune_layout::CompactStyle) -> bool {
    style.display() == Display::Flex
        && matches!(
            style.flex_direction(),
            TaffyFlexDirection::Column | TaffyFlexDirection::ColumnReverse
        )
}

#[cfg(debug_assertions)]
fn parse_overflow_warn_env(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
rune_core::tls::thread_local! {
    static FAKE_OVERFLOW_WARN_ENV: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
    static RESIZE_WARN_CAPTURE: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Overrides `RUNE_OVERFLOW_WARN` on the current thread until dropped so tests can verify opt-in
/// resize stderr logging without mutating process-global environment variables.
#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub struct FakeOverflowWarnEnv {
    previous: Option<Option<String>>,
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
impl FakeOverflowWarnEnv {
    #[doc(hidden)] pub fn new(value: Option<&str>) -> Self {
        let next = Some(value.map(str::to_owned));
        let previous = FAKE_OVERFLOW_WARN_ENV.with(|slot| slot.replace(next));
        Self { previous }
    }
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
impl Drop for FakeOverflowWarnEnv {
    fn drop(&mut self) {
        FAKE_OVERFLOW_WARN_ENV.with(|slot| {
            slot.replace(self.previous.take());
        });
    }
}

/// Captures debug-build resize overflow notices on the current thread for unit tests.
#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
#[doc(hidden)] pub struct ResizeWarnCapture {
    previous: Option<Vec<String>>,
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
impl ResizeWarnCapture {
    #[doc(hidden)] pub fn new() -> Self {
        let previous = RESIZE_WARN_CAPTURE.with(|slot| slot.replace(Some(Vec::new())));
        Self { previous }
    }

    #[doc(hidden)] pub fn take(&self) -> Vec<String> {
        RESIZE_WARN_CAPTURE.with(|slot| {
            slot.borrow_mut()
                .as_mut()
                .map(std::mem::take)
                .unwrap_or_default()
        })
    }
}

#[cfg(all(any(test, feature = "test-helpers"), debug_assertions))]
impl Drop for ResizeWarnCapture {
    fn drop(&mut self) {
        RESIZE_WARN_CAPTURE.with(|slot| {
            slot.replace(self.previous.take());
        });
    }
}

#[cfg(debug_assertions)]
fn overflow_warn_enabled() -> bool {
    #[cfg(any(test, feature = "test-helpers"))]
    if let Some(res) = FAKE_OVERFLOW_WARN_ENV.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|val| val.as_deref().is_some_and(parse_overflow_warn_env))
    }) {
        return res;
    }
    rune_core::env::var(OVERFLOW_WARN_ENV)
        .as_deref()
        .is_some_and(parse_overflow_warn_env)
}

impl RuntimeCore {
    /// On-demand layout overflow inspection over the live committed element tree.
    ///
    /// Detects:
    /// - [`OverflowKind::Escape`]: laid-out elements extending horizontally past their parent by
    ///   more than `1.0` pt, reporting the outermost escaping element only while skipping direct
    ///   children of scroll parents, descendants of horizontal-scroll (`scroll_x`/`scroll_xy`) or
    ///   `clip_fade*`/`clip_soft`/`clip_x` parents, anchored/overlay/portal subtrees, zero-width
    ///   anchor parents, and marks `<= 8×8` pt.
    /// - [`OverflowKind::UnwrappedText`]: unwrapped, untruncated, unclamped text elements whose
    ///   shaped width exceeds their content box by more than `1.0` pt (single-line text inputs are
    ///   exempt).
    /// - [`OverflowKind::UnbreakableWord`]: wrapped text elements (including multi-line editable
    ///   fields) with a line or unbreakable word wider than their content box by more than `1.0`
    ///   pt (single-line text inputs are exempt).
    pub fn overflow_warnings(&self) -> Vec<OverflowWarning> {
        let len = self.tree.live_len();
        if len == 0 {
            return Vec::new();
        }
        let scale = if self.env.scale.is_finite() && self.env.scale > 0.0 {
            self.env.scale
        } else {
            1.0
        };
        let mut flags = vec![0u8; len];
        let mut out = Vec::new();

        for i in self.tree.walk_present() {
            let n = self.tree.node(i);
            let parent_flags = n
                .parent()
                .filter(|&p| self.tree.is_present(p))
                .map_or(0, |p| flags[p]);

            let skip_self = (parent_flags & SKIP_SUBTREE) != 0
                || n.is_moved_stub()
                || n.hidden()
                || self.subtree_exiting(i)
                || is_elided_inline_child_tree(&self.tree, self.geom(), i);
            if skip_self {
                flags[i] = SKIP_SUBTREE;
                continue;
            }

            let overlay_or_portal = is_overlay_or_portal(n);
            let mut my_flags = parent_flags & (SKIP_ESCAPE_DESCENDANTS | ESCAPED_SUBTREE);
            if overlay_or_portal || clips_escape_descendants(n) {
                my_flags |= SKIP_ESCAPE_DESCENDANTS;
            }

            // 1. Escape: horizontal overflow > 1.0 pt past parent (outermost escaping node only).
            if !overlay_or_portal
                && (parent_flags & (SKIP_ESCAPE_DESCENDANTS | ESCAPED_SUBTREE)) == 0
                && let Some(pi) = n.parent().filter(|&p| self.tree.is_present(p))
            {
                let parent = self.tree.node(pi);
                let (nt, pt) = (self.node_target(i), self.node_target(pi));
                if parent.scroll.is_none() && rect_finite(nt) && rect_finite(pt) {
                    let parent_w = pt[2] - pt[0];
                    let child_w = nt[2] - nt[0];
                    let child_h = nt[3] - nt[1];
                    let is_small_mark = child_w <= MARK_MAX_PT && child_h <= MARK_MAX_PT;
                    if parent_w > ZERO_WIDTH_EPS_PT && !is_small_mark {
                        let left_over = (pt[0] - nt[0]).max(0.0);
                        let right_over = (nt[2] - pt[2]).max(0.0);
                        let overflow_pt = left_over.max(right_over);
                        if overflow_pt > OVERFLOW_THRESHOLD_PT {
                            my_flags |= ESCAPED_SUBTREE;
                            let path = n.path.to_string();
                            let message =
                                format!("overflow: {path} {overflow_pt:.1}pt past its parent");
                            out.push(OverflowWarning {
                                path,
                                kind: OverflowKind::Escape,
                                overflow_pt,
                                message,
                            });
                        }
                    }
                }
            }

            flags[i] = my_flags;

            // 2. Text overflow: unwrapped text past its content box, or wrapped text (including
            // multi-line editable fields) with a line/word wider than its content box. Single-line
            // scrollable text inputs are exempt.
            let Some(spec) = n.text_spec() else {
                continue;
            };
            let Some(laid) = n.text_layout() else {
                continue;
            };
            if n.run_layout.is_some()
                || spec.positioned().is_some()
                || spec.has_text_path()
                || n.input.as_deref().is_some_and(|inp| inp.single_line)
                || (spec.display_str(n.input.as_deref()).is_empty()
                    && spec.cold.inline_boxes.is_empty())
                || !rect_finite(self.node_target(i))
            {
                continue;
            }
            let nt = self.node_target(i);
            let ins = self.node_inset(n);
            let outer_w = self
                .motion
                .reflow_widths
                .get(&n.id)
                .map_or(nt[2] - nt[0], |reflow| reflow.width);
            let box_w = (outer_w - ins[0] - ins[2]).max(0.0);
            if !box_w.is_finite() {
                continue;
            }

            if !spec.wrap {
                if spec.truncate || spec.truncate_fade || spec.max_lines > 0 {
                    continue;
                }
                let overflow_pt = laid.view().width() / scale - box_w;
                if overflow_pt.is_finite() && overflow_pt > OVERFLOW_THRESHOLD_PT {
                    let path = n.path.to_string();
                    let message =
                        format!("overflow: {path} {overflow_pt:.1}pt unwrapped text past its box");
                    out.push(OverflowWarning {
                        path,
                        kind: OverflowKind::UnwrappedText,
                        overflow_pt,
                        message,
                    });
                }
            } else if !spec.truncate && !spec.truncate_fade {
                let overflow_pt = match laid.view() {
                    TextFlow::Columns(c) => (c.layout.width() - c.col_width) / scale,
                    flow => flow.width() / scale - box_w,
                };
                if overflow_pt.is_finite() && overflow_pt > OVERFLOW_THRESHOLD_PT {
                    let path = n.path.to_string();
                    let message = format!(
                        "overflow: {path} {overflow_pt:.1}pt unbreakable word past its box"
                    );
                    out.push(OverflowWarning {
                        path,
                        kind: OverflowKind::UnbreakableWord,
                        overflow_pt,
                        message,
                    });
                }
            }
        }

        out
    }

    /// Opt-in diagnostic listing editable text fields kept at the 280 pt default width inside an
    /// explicit form-field group (`role="group"`, such as `rune_kit::Field`) whose content width
    /// differs from 280 pt, or inside a vertical flex column at least 560 pt (`2×`) wide.
    ///
    /// Kept separate from [`Self::overflow_warnings`] and default `--tree` `"warnings"` so
    /// standalone 280 pt fields never trip overflow assertions.
    pub fn default_width_warnings(&self) -> Vec<String> {
        let order: Vec<usize> = self.tree.walk_present().collect();
        if order.is_empty() {
            return Vec::new();
        }
        let len = self.tree.live_len();
        let mut skipped = vec![false; len];
        let mut in_textbox = vec![false; len];
        let mut has_editable = vec![false; len];

        for &i in &order {
            let n = self.tree.node(i);
            let parent_skipped = n
                .parent()
                .filter(|&p| self.tree.is_present(p))
                .is_some_and(|p| skipped[p]);
            if parent_skipped
                || n.is_moved_stub()
                || n.hidden()
                || self.subtree_exiting(i)
                || is_overlay_or_portal(n)
                || is_elided_inline_child_tree(&self.tree, self.geom(), i)
            {
                skipped[i] = true;
                continue;
            }
            if n.input.is_some() {
                has_editable[i] = true;
            }
        }

        for &i in order.iter().rev() {
            if skipped[i] || !has_editable[i] {
                continue;
            }
            if let Some(p) = self.tree.parent_of(i).filter(|&p| self.tree.is_present(p))
                && !skipped[p]
            {
                has_editable[p] = true;
            }
        }

        let mut out = Vec::new();
        for &i in &order {
            if skipped[i] {
                continue;
            }
            let n = self.tree.node(i);
            let parent_in_textbox = n
                .parent()
                .filter(|&p| self.tree.is_present(p))
                .is_some_and(|p| in_textbox[p]);
            let is_textbox_root = !parent_in_textbox
                && has_editable[i]
                && (n.input.is_some() || matches!(n.role(), "textbox" | "searchbox"));
            in_textbox[i] = parent_in_textbox || is_textbox_root;

            if !is_textbox_root {
                continue;
            }
            let Some(style) = self.commit.layout.mounted_style(n.id.0, n.taffy) else {
                continue;
            };
            if !is_default_field_width(style.size().width) {
                continue;
            }
            let Some(pi) = n.parent().filter(|&p| self.tree.is_present(p) && !skipped[p]) else {
                continue;
            };
            let parent = self.tree.node(pi);
            let pt = self.node_target(pi);
            if !rect_finite(pt) {
                continue;
            }
            let Some(parent_style) = self.commit.layout.mounted_style(parent.id.0, parent.taffy)
            else {
                continue;
            };
            if !is_vertical_flex_column(parent_style) {
                continue;
            }
            let pins = self.node_inset(parent);
            let parent_inner_w = (pt[2] - pt[0] - pins[0] - pins[2]).max(0.0);
            let in_field_group = parent.explicit_group()
                && (parent_inner_w - DEFAULT_FIELD_WIDTH_PT).abs() > OVERFLOW_THRESHOLD_PT;
            let in_wide_column = parent_inner_w >= WIDE_COLUMN_MIN_PT;
            if in_field_group || in_wide_column {
                out.push(format!(
                    "default-width: {} stays at {:.1}pt inside {:.1}pt parent",
                    n.path, DEFAULT_FIELD_WIDTH_PT, parent_inner_w
                ));
            }
        }

        out
    }

    /// Debug-build opt-in stderr notice after a viewport resize commit when
    /// `RUNE_OVERFLOW_WARN=1` is set. Silent by default and compiled out in release builds.
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub fn warn_resize_overflows(&self) {
        if !overflow_warn_enabled() {
            return;
        }
        for w in self.overflow_warnings() {
            #[cfg(any(test, feature = "test-helpers"))]
            RESIZE_WARN_CAPTURE.with(|slot| {
                if let Some(buf) = slot.borrow_mut().as_mut() {
                    buf.push(w.message.clone());
                }
            });
            eprintln!("rune: {}", w.message);
        }
    }
}
