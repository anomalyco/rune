//! Element tree construction and handler wiring for [`super::CodeEditor`].

use std::borrow::Cow;

use std::ops::Range;

use rune::{
    El, KeyHandler, MotionIntent, ScrollPos, ScrollSpec, Span, Spring, TextEdit, TextHighlight,
    col, el, row,
};
use super::anchor::{CodeLayoutHandle, CodeLayoutOptions, CodeLayoutSnapshot};
use super::brackets::find_matching_bracket;
use super::edit::{EditOptions, handle_code_key};
use super::fold::{FoldMap, resolve_line_starts};
use super::gutter::{
    GutterOptions, GutterPlan, active_line_bg, build_gutter, gutter_caches_slot,
    resolve_gutter_width_with_folds,
};
use super::highlight::resolve_spans;
use super::{CodeEditor, EditorScrollBar, PAD_X, PAD_Y};
use crate::controls::text_input::{editor_input, field_shell, name_field};
use crate::syntax::{SyntaxTheme, hash_of};
use crate::{Kit, ScrollBar, ScrollBarStyle, State};

/// Borrows `edit.text` zero-copy when no display transforms, IME preedit, or secure masking are
/// active, and computes the caret's byte offset in the resulting display text.
pub(super) fn display_text_and_caret(edit: &TextEdit) -> (Cow<'_, str>, usize) {
    if !edit.has_display_transforms() && edit.preedit().is_none() && !edit.is_masked() {
        return (Cow::Borrowed(&edit.text), edit.focus.min(edit.text.len()));
    }
    let (owned, pre_range) = edit.display();
    let caret = match pre_range {
        Some((pre_start, pre_end)) => {
            let rel = edit
                .preedit()
                .and_then(|(_, cursor)| cursor.map(|(_, b)| b))
                .unwrap_or(pre_end - pre_start)
                .min(pre_end - pre_start);
            (pre_start + rel).min(owned.len())
        }
        None => edit.display_index(edit.focus).min(owned.len()),
    };
    (Cow::Owned(owned), caret)
}

impl CodeEditor {
    /// Builds the code editor element tree using tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let style = self.style.unwrap_or(k.ty.mono);
        let line_px = style.line_px();
        let red = self.invalid && !disabled && (k.invalid_text || self.plain);
        let ink = if red { c.danger.fg } else { c.text_base };
        let hint = if red { c.danger.fg } else { k.field_placeholder_color() };

        let mut edit = self.edit;
        edit.sync_invariants();

        // Compute wrap width and gutter/active-line plan only when needed.
        let site_key = hash_of((
            self.site.file(),
            self.site.line(),
            self.site.column(),
            self.label.as_deref(),
            self.language.as_deref(),
            self.width.map(f32::to_bits),
        ));
        let show_active_line = self.highlight_active_line && !disabled;
        let need_source_meta = !self.folds.is_empty() || self.layout_handle.is_some();
        let source_starts = need_source_meta.then(|| resolve_line_starts(&edit.text, None));
        let source_line_count = source_starts.as_ref().map_or(0, Vec::len);
        let fold_map = if !self.folds.is_empty() && !edit.is_secure() {
            FoldMap::new(source_line_count, &self.folds)
        } else {
            FoldMap::empty(source_line_count)
        };
        let has_folds = fold_map.has_folds();
        let fold_conceal: Vec<Range<usize>> = if fold_map.has_collapsed() {
            let starts = source_starts.as_deref().unwrap_or(&[]);
            let ranges = fold_map.concealed_byte_ranges_with_starts(&edit.text, starts);
            if edit.has_concealed() {
                let mut merged = Vec::with_capacity(edit.concealed().len() + ranges.len());
                merged.extend_from_slice(edit.concealed());
                merged.extend(ranges);
                merged
            } else {
                ranges
            }
        } else {
            Vec::new()
        };

        let gutter_slot = self.wrap.then(gutter_caches_slot);
        let cached_w = gutter_slot.as_ref().and_then(|s| s.borrow().wrap_width(site_key));
        let resolve_wrap = |lc: usize| -> Option<f32> {
            if !self.wrap {
                return None;
            }
            cached_w.or_else(|| {
                let estimated_gutter = if self.line_numbers {
                    resolve_gutter_width_with_folds(
                        self.first_line,
                        lc,
                        style,
                        self.gutter_digits,
                        self.gutter_width,
                        has_folds,
                    )
                } else {
                    0.0
                };
                self.width.map(|w| (w - estimated_gutter - 2.0 * PAD_X).max(1.0))
            })
        };

        let mut plan_wrap_width = None;
        let plan = if self.line_numbers || show_active_line {
            if has_folds {
                let focus_clamped = edit.focus.min(edit.text.len());
                let active_src = edit.text.as_bytes()[..focus_clamped]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count();
                let display_text = if !edit.has_display_transforms()
                    && edit.preedit().is_none()
                    && !edit.is_masked()
                {
                    fold_map.display_text(&edit.text, None)
                } else {
                    let mut tmp = edit.clone();
                    if !fold_conceal.is_empty() {
                        tmp.set_concealed(fold_conceal.iter().cloned());
                    }
                    Cow::Owned(display_text_and_caret(&tmp).0.into_owned())
                };
                let wrap_width = resolve_wrap(source_line_count);
                plan_wrap_width = wrap_width;
                GutterPlan::build_with_folds(
                    &edit.text,
                    &display_text,
                    source_line_count,
                    style,
                    GutterOptions {
                        first_line: self.first_line,
                        min_digits: self.gutter_digits,
                        explicit_width: self.gutter_width,
                        active_line: Some(active_src),
                        wrap_width,
                        wrap_anywhere: self.wrap_anywhere,
                        line_starts: None,
                        format_numbers: self.line_numbers,
                    },
                    Some(&fold_map),
                )
            } else {
                let (display_text, display_caret) = display_text_and_caret(&edit);
                let bytes = display_text.as_bytes();
                let caret_clamped = display_caret.min(bytes.len());
                let active_line = bytes[..caret_clamped].iter().filter(|&&b| b == b'\n').count();
                let tail_newlines = bytes[caret_clamped..].iter().filter(|&&b| b == b'\n').count();
                let line_count = active_line + tail_newlines + 1;
                let wrap_width = resolve_wrap(line_count);
                plan_wrap_width = wrap_width;
                GutterPlan::build_with_folds(
                    &display_text,
                    &display_text,
                    line_count,
                    style,
                    GutterOptions {
                        first_line: self.first_line,
                        min_digits: self.gutter_digits,
                        explicit_width: self.gutter_width,
                        active_line: Some(active_line),
                        wrap_width,
                        wrap_anywhere: self.wrap_anywhere,
                        line_starts: None,
                        format_numbers: self.line_numbers,
                    },
                    None,
                )
            }
        } else {
            GutterPlan::default()
        };

        if let Some(handle) = &self.layout_handle {
            let starts = source_starts.unwrap_or_else(|| resolve_line_starts(&edit.text, None));
            let wrap_width = if self.line_numbers || show_active_line {
                plan_wrap_width
            } else {
                resolve_wrap(starts.len())
            };
            let wrap_settled = !self.wrap || cached_w.is_some();
            let snapshot = CodeLayoutSnapshot::build_with_folds(
                &edit.text,
                starts,
                fold_map,
                CodeLayoutOptions {
                    style,
                    first_line: self.first_line,
                    pad_y: PAD_Y,
                    wrap_width,
                    wrap_anywhere: self.wrap_anywhere,
                    line_starts: None,
                },
            );
            handle.publish_snapshot(snapshot, wrap_settled);
        }

        // Syntax highlighting spans (cached per revision) + user spans.
        let theme = self.syntax_theme.unwrap_or_else(|| SyntaxTheme::from_kit(k));
        let syntax_spans = resolve_spans(
            self.highlighter.as_ref(),
            self.highlight_key,
            self.language.as_deref(),
            &theme,
            &edit.text,
        );
        let mut spans: Vec<Span> = Vec::with_capacity(syntax_spans.len() + self.extra_spans.len());
        spans.extend(syntax_spans.iter().cloned());
        spans.extend(self.extra_spans);

        // Inner text_input setup.
        let min_inner = match self.height {
            Some(h) => (h - 2.0 * PAD_Y).max(line_px),
            None => match self.max_height {
                Some(h) => (self.rows as f32 * line_px).min((h - 2.0 * PAD_Y).max(line_px)),
                None => self.rows as f32 * line_px,
            },
        };

        let mut field = editor_input(k, &edit, style, ink, self.placeholder.clone(), hint)
            .w_full()
            .min_h(min_inner)
            .line_home_end(self.line_home_end)
            .reveal_caret_on_focus(self.reveal_caret_on_focus)
            .spellcheck(self.spellcheck)
            .trailing_space_on_double_click(self.trailing_space_on_double_click)
            .invalid(self.invalid)
            .read_only(self.read_only);
        field = name_field(
            field,
            self.label.as_deref(),
            &self.placeholder,
            self.description.as_deref(),
            disabled,
        );
        if !self.wrap {
            field = field.nowrap();
            if let Some(h) = self.layout_handle.clone() {
                field = field.on_layout_any(move |rect, tx| {
                    h.record_text_rect(rect, true);
                    tx.live_only();
                });
            }
        } else {
            if self.wrap_anywhere {
                field = field.wrap_anywhere();
            }
            if let Some(slot) = gutter_slot {
                let h = self.layout_handle.clone();
                field = field.on_layout_any(move |rect, tx| {
                    let changed = slot.borrow_mut().update_wrap_width(site_key, rect[2]);
                    if let Some(handle) = &h {
                        handle.record_text_rect(rect, !changed);
                    }
                    if !changed {
                        tx.live_only();
                    }
                });
            }
        }
        if !spans.is_empty() {
            field = field.spans(spans);
        }
        if !fold_conceal.is_empty() {
            field = field.conceal(fold_conceal);
        }
        if !self.line_fills.is_empty() {
            field = field.line_fills(self.line_fills);
        }
        if let Some(color) = self.caret_color {
            field = field.caret_color(color);
        }
        if let Some(blink) = self.caret_blink {
            field = field.caret_blink(blink);
        }
        if let Some(style) = self.caret_style {
            field = field.caret_style(style);
        }
        if let Some(color) = self.selection_color {
            field = field.selection_color(color);
        }
        if let Some(sel) = self.selection_style {
            field = field.selection_style(sel);
        }
        if self.field_menu_disabled {
            field = field.without_field_menu();
        }

        // Paint-only matching bracket highlights (zero text reshaping).
        if self.highlight_matching_brackets
            && !disabled
            && !edit.is_composing()
            && edit.anchor == edit.focus
            && let Some((open, close)) = find_matching_bracket(&edit.text, edit.focus)
        {
            let bg = c.border_focus.alpha(if k.dark { 0.24 } else { 0.16 });
            let ring = c.border_focus.alpha(if k.dark { 0.55 } else { 0.45 });
            field = field.text_highlights([
                TextHighlight::new(open..open + 1, bg).ring(ring, 1.0).pad(0.5).radius(2.0).vpad(0.0),
                TextHighlight::new(close..close + 1, bg).ring(ring, 1.0).pad(0.5).radius(2.0).vpad(0.0),
            ]);
        }

        // Attach interactive handlers when enabled.
        if !disabled {
            let edit_opts = EditOptions {
                indent: self.indent,
                indent_with_tab: self.indent_with_tab,
                auto_indent: self.auto_indent,
                auto_close_pairs: self.auto_close_pairs,
            };
            let read_only = self.read_only;
            let lens_for_key = self.lens.clone();
            let user_key = self.on_key;
            let change_for_key = self.on_change.clone();
            let sel_for_key = self.on_selection.clone();

            if let Some(lens) = self.lens {
                field = field.on_edit_handler(lens);
            }
            if let Some(f) = self.on_submit {
                field = field.on_submit_handler(f);
            }
            if !read_only && let Some(lens) = lens_for_key {
                let composed = KeyHandler::from_erased(move |mut s, ev, tx| {
                    if let Some(hook) = &user_key && hook.call(s.reborrow(), ev, tx) {
                        return true;
                    }
                    let Some((before_len, before_text_hash, before_sel, handled)) =
                        lens.try_call(s.reborrow()).map(|e| {
                            let before = (e.text.len(), hash_of(&e.text), (e.anchor, e.focus));
                            let handled = handle_code_key(e, ev, edit_opts);
                            (before.0, before.1, before.2, handled)
                        })
                    else {
                        return false;
                    };
                    if !handled {
                        return false;
                    }
                    let (text_changed, sel_changed) = lens.try_call(s.reborrow()).map_or((false, false), |e| {
                        let tc = e.text.len() != before_len || hash_of(&e.text) != before_text_hash;
                        let sc = (e.anchor, e.focus) != before_sel;
                        (tc, sc)
                    });
                    if text_changed && let Some(f) = &change_for_key {
                        f.call(s.reborrow(), tx);
                    }
                    if sel_changed && let Some(f) = &sel_for_key {
                        f.call(s.reborrow(), tx);
                    }
                    true
                });
                field = field.on_input_key_handler(composed);
            } else if let Some(user_key) = user_key {
                field = field.on_input_key_handler(user_key);
            }
            if let Some(f) = self.on_change {
                field = field.on_input_change_handler(f);
            }
            if let Some(f) = self.on_selection {
                field = field.on_input_selection_handler(f);
            }
            if let Some(f) = self.on_input_press {
                field = field.on_input_press_handler(f);
            }
            if let Some(f) = self.on_paste {
                field = field.on_input_paste_handler(f);
            }
            if let Some(f) = self.on_copy {
                field = field.on_input_copy_handler(f);
            }
            if let Some(f) = self.on_secondary {
                field = field.on_secondary_press_local_handler(f);
            }
            if let Some((build_menu, pick_menu)) = self.field_menu {
                field = field.field_menu_handler(build_menu, pick_menu);
            }
            if let Some(f) = self.on_blur {
                field = field.on_focus_lost_handler(f);
            }
            if let Some(f) = self.on_focus_change {
                field = field.on_focus_change_handler(f);
            }
        }

        // Active-line highlight colour (subtle layer tint that works in light & dark themes).
        let active_bg = (self.highlight_active_line && !disabled).then(|| active_line_bg(k));

        let mut code_pane = col()
            .key("code-pane")
            .py(PAD_Y)
            .px(PAD_X);
        if !self.wrap {
            code_pane = code_pane.w_full();
        }
        if let Some(bg) = active_bg {
            code_pane = code_pane.child(
                el().key("active-line")
                    .pin(Some(0.0), Some(PAD_Y + plan.active_y), Some(0.0), None)
                    .h(plan.active_h)
                    .fill(bg)
                    .motion(Spring::NONE)
                    .motion_intent(MotionIntent::STEP),
            );
        }
        code_pane = code_pane.child(field);

        let bar_style = match self.scroll_bar {
            EditorScrollBar::None => None,
            EditorScrollBar::Kit => Some(ScrollBarStyle::from_kit(k)),
            EditorScrollBar::Styled(s) => Some(s),
        };

        let code_slot = if self.wrap {
            code_pane.grow(1.0).shrink().min_w(0.0)
        } else {
            let x_vp = col()
                .key("scroll-x")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .scroll_x()
                .child(code_pane);
            match bar_style {
                Some(s) => ScrollBar::scroll_bar_styled(x_vp, s.horizontal()),
                None => x_vp,
            }
        };

        let mut body = row().key("body").w_full().items_start();
        if self.line_numbers {
            body = body.child(build_gutter(
                k,
                &plan,
                style,
                PAD_Y,
                min_inner,
                active_bg,
                self.on_fold_toggle.as_ref(),
                disabled,
            ));
        }
        body = body.child(code_slot);

        let content = wrap_scroll_content(
            body,
            self.height,
            self.max_height,
            min_inner,
            line_px,
            PAD_Y,
            bar_style,
            self.layout_handle.as_ref(),
        );

        let mut root = col().role("textbox").child(content);
        if !self.plain {
            root = root.clip_rounded(k.field_metrics().radius);
        }
        root = match self.width {
            Some(w) => root.w(w),
            None => root.w_full(),
        };
        field_shell(k, root, self.plain, self.state, self.invalid, edit.focused)
    }
}

/// Wraps `body` in a vertical scroll viewport (with optional scroll bar) when `height` or
/// `max_height` is specified; otherwise sets its minimum height directly.
#[allow(clippy::too_many_arguments)]
pub(super) fn wrap_scroll_content(
    body: El,
    height: Option<f32>,
    max_height: Option<f32>,
    min_inner: f32,
    line_px: f32,
    pad_y: f32,
    bar_style: Option<ScrollBarStyle>,
    layout_handle: Option<&CodeLayoutHandle>,
) -> El {
    let attach_scroll = |vp: El| -> El {
        if let Some(handle) = layout_handle {
            let h = handle.clone();
            vp.chain_scroll_offset(move |pos: ScrollPos| {
                h.set_scroll_offset(pos.offset);
            })
        } else {
            vp
        }
    };
    if let Some(h) = height {
        let vp_h = h.max(line_px + 2.0 * pad_y);
        let vp = attach_scroll(
            col()
                .key("scroll")
                .w_full()
                .h(vp_h)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(body),
        );
        match bar_style {
            Some(s) => ScrollBar::scroll_bar_styled(vp, s),
            None => vp,
        }
    } else if let Some(h) = max_height {
        let max_h = h.max(line_px + 2.0 * pad_y);
        let min_h = (min_inner + 2.0 * pad_y).min(max_h);
        let vp = attach_scroll(
            col()
                .key("scroll")
                .w_full()
                .shrink()
                .min_h(min_h)
                .max_h(max_h)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(body),
        );
        match bar_style {
            Some(s) => ScrollBar::scroll_bar_styled(vp, s),
            None => vp,
        }
    } else {
        body.min_h(min_inner + 2.0 * pad_y)
    }
}
