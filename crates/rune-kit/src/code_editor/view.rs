//! Element tree construction and handler wiring for [`super::CodeEditor`].

use std::rc::Rc;

use rune::{El, MotionIntent, ScrollSpec, Span, Spring, TextHighlight, col, el, row};

use super::bind::KeyFn;
use super::brackets::find_matching_bracket;
use super::edit::{EditOptions, handle_code_key};
use super::gutter::{GutterPlan, build_gutter, cached_wrap_width, update_wrap_width};
use super::highlight::resolve_spans;
use super::{CodeEditor, EditorScrollBar, PAD_X, PAD_Y};
use crate::controls::text_input::{editor_input, field_shell, name_field};
use crate::syntax::{SyntaxTheme, hash_of};
use crate::{Kit, ScrollBar, ScrollBarStyle, State};

impl CodeEditor {
    /// Builds the code editor element tree using tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let style = self.style.unwrap_or(k.ty.mono);
        let line_px = style.line_px();
        let red = self.invalid && !disabled && (k.invalid_text || self.plain);
        let ink = if red { c.danger.fg } else { c.text_base };
        let hint = if red { c.danger.fg } else { c.text_faint };

        // Active line and display text for gutter alignment.
        let mut edit = self.edit;
        edit.sync_invariants();
        let (display_text, _) = edit.display();
        let active_line = edit.line_of_byte(edit.focus);

        // Compute wrap width for soft-wrap gutter alignment when wrapping is enabled.
        let site_key = hash_of((
            self.site.file(),
            self.site.line(),
            self.site.column(),
            self.label.as_deref(),
            self.language.as_deref(),
        ));
        let estimated_gutter = if self.line_numbers {
            GutterPlan::build(&display_text, style, active_line, None).gutter_width
        } else {
            0.0
        };
        let runtime_id = rune::current_runtime_id();
        let wrap_width = if self.wrap {
            cached_wrap_width(runtime_id, site_key).or_else(|| {
                self.width.map(|w| (w - estimated_gutter - 2.0 * PAD_X).max(1.0))
            })
        } else {
            None
        };
        let plan = GutterPlan::build(&display_text, style, active_line, wrap_width);

        // Syntax highlighting spans (cached per revision) + user spans.
        let theme = self.syntax_theme.unwrap_or_else(|| SyntaxTheme::from_kit(k));
        let syntax_spans = resolve_spans(
            self.highlighter.as_ref(),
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
        } else {
            field = field.on_layout_any(move |rect, tx| {
                if !update_wrap_width(runtime_id, site_key, rect[2]) {
                    tx.live_only();
                }
            });
        }
        if !spans.is_empty() {
            field = field.spans(spans);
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
        if let Some(color) = self.selection_color {
            field = field.selection_color(color);
        }
        if let Some(sel) = self.selection_style {
            field = field.selection_style(sel);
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
        if !disabled && let Some(bind) = self.bind {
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
                field = bind.edit(field, lens);
            }
            if let Some(f) = self.on_submit {
                field = bind.submit(field, f);
            }
            if user_key.is_some() || (!read_only && lens_for_key.is_some()) {
                let composed: KeyFn = Rc::new(move |s, ev, tx| {
                    if let Some(hook) = &user_key && hook(s, ev, tx) {
                        return true;
                    }
                    if read_only {
                        return false;
                    }
                    let Some(lens) = &lens_for_key else { return false };
                    let (before_len, before_text_hash, before_sel) = {
                        let e = lens(s);
                        (e.text.len(), hash_of(&e.text), (e.anchor, e.focus))
                    };
                    let handled = handle_code_key(lens(s), ev, edit_opts);
                    if !handled {
                        return false;
                    }
                    let (text_changed, sel_changed) = {
                        let e = lens(s);
                        let tc = e.text.len() != before_len || hash_of(&e.text) != before_text_hash;
                        let sc = (e.anchor, e.focus) != before_sel;
                        (tc, sc)
                    };
                    if text_changed && let Some(f) = &change_for_key {
                        f(s, tx);
                    }
                    if sel_changed && let Some(f) = &sel_for_key {
                        f(s, tx);
                    }
                    true
                });
                field = bind.input_key(field, composed);
            }
            if let Some(f) = self.on_change {
                field = bind.input_change(field, f);
            }
            if let Some(f) = self.on_selection {
                field = bind.input_selection(field, f);
            }
            if let Some(f) = self.on_paste {
                field = bind.input_paste(field, f);
            }
            if let Some(f) = self.on_copy {
                field = bind.input_copy(field, f);
            }
            if let Some(f) = self.on_secondary {
                field = bind.secondary_press(field, f);
            }
            if let Some((build_menu, pick_menu)) = self.field_menu {
                field = bind.field_menu(field, build_menu, pick_menu);
            }
            if let Some(f) = self.on_blur {
                field = bind.focus_lost(field, f);
            }
            if let Some(f) = self.on_focus_change {
                field = bind.focus_change(field, f);
            }
        }

        // Active-line highlight colour (subtle layer tint that works in light & dark themes).
        let active_bg = (self.highlight_active_line && !disabled).then(|| {
            c.hover.alpha(if k.dark {
                (c.hover.a * 1.1).clamp(0.05, 0.14)
            } else {
                (c.hover.a * 1.1).clamp(0.04, 0.10)
            })
        });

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
            body = body.child(build_gutter(k, &plan, style, PAD_Y, min_inner, active_bg));
        }
        body = body.child(code_slot);

        let content = if let Some(h) = self.height {
            let vp_h = h.max(line_px + 2.0 * PAD_Y);
            let vp = col()
                .key("scroll")
                .w_full()
                .h(vp_h)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(body);
            match bar_style {
                Some(s) => ScrollBar::scroll_bar_styled(vp, s),
                None => vp,
            }
        } else if let Some(h) = self.max_height {
            let max_h = h.max(line_px + 2.0 * PAD_Y);
            let min_h = (min_inner + 2.0 * PAD_Y).min(max_h);
            let vp = col()
                .key("scroll")
                .w_full()
                .shrink()
                .min_h(min_h)
                .max_h(max_h)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(body);
            match bar_style {
                Some(s) => ScrollBar::scroll_bar_styled(vp, s),
                None => vp,
            }
        } else {
            body.min_h(min_inner + 2.0 * PAD_Y)
        };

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
