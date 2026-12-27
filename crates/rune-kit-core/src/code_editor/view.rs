//! Element tree construction and handler wiring for [`super::CodeEditor`].

use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use rune::{
    Color, Direction, El, KeyHandler, MotionIntent, ScrollPos, ScrollSpec, Spring, TextEdit, TextHighlight, TextStyle,
    col, el, row,
};

use super::anchor::{
    CodeLayoutHandle, CodeLayoutOptions, CodeLayoutSnapshot, SnapshotCacheQuery, SnapshotTextProbe, line_index_for_byte,
};
use super::brackets::find_matching_bracket;
use super::edit::{EditOptions, handle_code_key};
use super::fold::{FoldMap, resolve_line_starts};
use super::gutter::{
    EditorGutterSelect, GutterCaches, GutterLineFill, GutterOptions, GutterPlan, ProjectedRowFill, active_line_bg,
    build_code_pane_row_fills, build_gutter, gutter_caches_slot, project_display_line_fills, project_line_fills,
};
use super::{CodeEditor, CodeSurfaceOpts};
use crate::controls::text_input::{editor_input_spec, field_shell, name_field};
use crate::{Kit, ScrollBar, ScrollBarStyle, State};

/// Chains `$field = $field.$method(v)` for every `Some(v)` option, in order.
macro_rules! with_some {
    ($field:ident: $($opt:expr => $method:ident),+ $(,)?) => {
        $(if let Some(v) = $opt {
            $field = $field.$method(v);
        })+
    };
}

/// `\n` bytes in `s`, counted eight bytes at a time via carry-free MSB-masked SWAR.
#[inline]
pub(super) fn count_newlines(s: &[u8]) -> usize {
    let (chunks, rem) = s.as_chunks::<8>();
    let mut n = 0usize;
    for &c in chunks {
        let xor = u64::from_le_bytes(c) ^ 0x0a0a_0a0a_0a0a_0a0a;
        let eq_lo = (xor & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f);
        let eq = !(eq_lo | xor | 0x7f7f_7f7f_7f7f_7f7f);
        n += eq.count_ones() as usize;
    }
    n + rem.iter().filter(|&&b| b == b'\n').count()
}

/// Steps a forward selection whose active `focus` lands immediately after `'\n'` back by one byte
/// so the active-line band and gutter highlight stay on the last selected line.
#[inline]
fn step_back_trailing_newline(bytes: &[u8], anchor: usize, focus: usize) -> usize {
    let a = anchor.min(bytes.len());
    let f = focus.min(bytes.len());
    if f > a && bytes[f - 1] == b'\n' { f - 1 } else { f }
}

/// Borrows `edit.text` zero-copy when no display transforms, IME preedit, or secure masking are
/// active, and computes the caret's byte offset in the resulting display text.
pub(super) fn display_text_and_caret(edit: &TextEdit) -> (Cow<'_, str>, usize) {
    if !edit.has_display_transforms() && edit.preedit().is_none() && !edit.is_masked() {
        return (
            Cow::Borrowed(&edit.text),
            step_back_trailing_newline(edit.text.as_bytes(), edit.anchor, edit.focus),
        );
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
        None => {
            let (da, df) = edit.display_selection_range(edit.anchor, edit.focus);
            step_back_trailing_newline(owned.as_bytes(), da, df)
        }
    };
    (Cow::Owned(owned), caret)
}

impl CodeEditor {
    /// Builds the code editor element tree using tokens from `k`.
    pub fn build(mut self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let style = self.surface.style.unwrap_or(k.ty.mono);
        let line_px = style.line_px();
        let red = self.invalid && !disabled && (k.invalid_text || self.surface.plain);
        let (ink, hint) = if red { (c.danger.fg, c.danger.fg) } else { (c.text_base, k.field_placeholder_color()) };

        let mut spec = self.spec;
        spec.edit.sync_invariants();
        spec.edit.set_line_home_end(self.line_home_end);
        let edit = &mut spec.edit;

        // Compute wrap width and gutter/active-line plan only when needed.
        let lang = self.language.as_deref();
        let model_id = self.lens.is_some().then(|| edit.model_id());
        self.surface.model_id = model_id;
        let call_site_key = self.surface.layout_site_key();
        let base_site_key = self.surface.site_key(lang, self.highlight_key, model_id);
        let is_secure = edit.is_secure();
        let line_fills = std::mem::take(&mut self.surface.line_fills);
        let project_line_fills_on = self.surface.line_fills_include_gutter && !is_secure && !line_fills.is_empty();
        let gutter_line_fills =
            if is_secure { Vec::new() } else { std::mem::take(&mut self.surface.gutter_line_fills) };
        let overlays = std::mem::take(&mut self.rooms);
        let on_line_hover = (!disabled).then_some(overlays.on_hover).flatten();
        let show_active_line = self.highlight_active_line && !disabled;
        let has_plan = self.surface.line_numbers || show_active_line || project_line_fills_on || on_line_hover.is_some();
        let need_source_meta = !self.surface.folds.is_empty() || self.surface.layout_handle.is_some() || project_line_fills_on || !overlays.rooms.is_empty();
        let text_probe = SnapshotTextProbe::editor(
            model_id.unwrap_or_else(|| edit.model_id()), edit.content_revision(), edit.certified_text_hash(),
        );
        let cached_snap = self.surface.layout_handle.as_ref()
            .and_then(|h| h.matching_source_snapshot(&edit.text, text_probe, None));
        let owned_starts = (need_source_meta && cached_snap.is_none()).then(|| resolve_line_starts(&edit.text, None));
        let source_starts = cached_snap.as_deref().map(CodeLayoutSnapshot::line_starts).or(owned_starts.as_deref());
        let source_line_count = source_starts.map_or(0, <[usize]>::len);
        let fold_map = if !self.surface.folds.is_empty() && !is_secure {
            FoldMap::new(source_line_count, &self.surface.folds)
        } else {
            FoldMap::empty(source_line_count)
        };
        let has_folds = fold_map.has_folds();
        let cached_fold_match = cached_snap.as_deref().filter(|s| fold_map.has_collapsed() && *s.folds() == fold_map);
        let fold_byte_map = (fold_map.has_collapsed() && cached_fold_match.is_none())
            .then(|| fold_map.byte_map_with_starts(&edit.text, source_starts.unwrap_or(&[])));
        let active_byte_map = cached_fold_match.map(CodeLayoutSnapshot::byte_map).or(fold_byte_map.as_ref());
        let fold_conceal: Vec<Range<usize>> = if let Some(bm) = active_byte_map {
            if edit.has_concealed() {
                edit.concealed().iter().cloned().chain(bm.concealed_ranges()).collect()
            } else {
                bm.concealed_ranges().collect()
            }
        } else {
            Vec::new()
        };

        let (room_widgets, src_room_gaps) = super::rooms::resolve_line_rooms(overlays.rooms, &edit.text, source_starts.unwrap_or(&[]), &fold_map, is_secure);
        let line_buttons = if is_secure { Vec::new() } else { overlays.buttons };
        let pad_x = self.surface.pad_x;
        let pad_y = self.surface.pad_y;
        let explicit_wrap_width = self.surface.wrap_width;
        let gutter_slot = (self.wrap && explicit_wrap_width.is_none()).then(|| (gutter_caches_slot(), Rc::new(())));
        let site_key = gutter_slot
            .as_ref()
            .map_or(base_site_key, |(slot, pass)| slot.borrow_mut().claim_site_key(call_site_key, base_site_key, pass));
        let consumed_wrap = has_plan || self.surface.layout_handle.is_some();

        let mut used_wrap_width = None;
        let mut wrap_confirmed = !self.wrap;
        let mut expected_gutter_w = 0.0f32;
        let mut pad_x2 = 2.0 * pad_x;
        let mut wrap_pending = false;
        let mut active_line_for_syntax: Option<usize> = None;
        let (plan, room_gaps, row_fills) = if has_plan {
            let mut display_edit_tmp: Option<TextEdit> = None;
            let (display_text, line_count, active_line) = if has_folds {
                let focus_clamped = if edit.is_composing() {
                    edit.focus.min(edit.text.len())
                } else {
                    step_back_trailing_newline(edit.text.as_bytes(), edit.anchor, edit.focus)
                };
                let active_src = source_starts.map_or_else(
                    || count_newlines(&edit.text.as_bytes()[..focus_clamped]), |s| line_index_for_byte(s, focus_clamped),
                );
                let display_text = if !edit.has_display_transforms() && edit.preedit().is_none() && !edit.is_masked() {
                    active_byte_map.map_or(Cow::Borrowed(edit.text.as_str()), |bm| bm.display_text(&edit.text))
                } else {
                    let mut tmp = edit.view_snapshot();
                    if !fold_conceal.is_empty() {
                        tmp.set_concealed(fold_conceal.iter().cloned());
                    }
                    let text = Cow::Owned(display_text_and_caret(&tmp).0.into_owned());
                    display_edit_tmp = Some(tmp);
                    text
                };
                (display_text, source_line_count, active_src)
            } else {
                let (display_text, display_caret) = display_text_and_caret(edit);
                let caret_clamped = display_caret.min(display_text.len());
                let (line_count, active_line) = if let (Cow::Borrowed(_), Some(starts)) = (&display_text, source_starts) {
                    (starts.len(), line_index_for_byte(starts, caret_clamped))
                } else {
                    let bytes = display_text.as_bytes();
                    let active = count_newlines(&bytes[..caret_clamped]);
                    (active + count_newlines(&bytes[caret_clamped..]) + 1, active)
                };
                (display_text, line_count, active_line)
            };
            active_line_for_syntax = Some(active_line);
            let resolved = self.surface.resolve_wrap_width(
                self.wrap,
                gutter_slot.as_ref(),
                site_key,
                call_site_key,
                line_count,
                style,
                self.gutter_width,
                has_folds,
            );
            used_wrap_width = resolved.wrap_width;
            wrap_confirmed = resolved.confirmed;
            expected_gutter_w = resolved.expected_gutter_w;
            pad_x2 = resolved.pad_x2;
            wrap_pending = self.wrap && resolved.wrap_width.is_none();
            let source_text: &str = if has_folds { &edit.text } else { &display_text };
            let gutter_opts = GutterOptions {
                first_line: self.surface.first_line,
                min_digits: self.surface.gutter_digits,
                explicit_width: self.gutter_width,
                active_line: Some(active_line),
                wrap_width: resolved.wrap_width,
                wrap_pending,
                wrap_anywhere: self.wrap_anywhere,
                word_break: rune::WordBreak::Normal,
                // Keep `None` so `wrap_rows` stays on its `O(1)` identity hash, shares the default
                // cache key with `CodeView`, and preserves Tier 2 superblock scanning and skips.
                line_starts: None,
                format_numbers: self.surface.line_numbers,
            };
            let mut plan = if edit.is_secure() {
                GutterPlan::build_with_folds_secure(
                    source_text,
                    &display_text,
                    line_count,
                    style,
                    gutter_opts,
                    has_folds.then_some(&fold_map),
                    active_byte_map,
                )
            } else {
                GutterPlan::build_with_folds(
                    source_text,
                    &display_text,
                    line_count,
                    style,
                    gutter_opts,
                    has_folds.then_some(&fold_map),
                    active_byte_map,
                )
            };
            let room_gaps = super::rooms::apply_line_rooms(&mut plan, &src_room_gaps);
            let row_fills = if project_line_fills_on {
                if edit.has_display_transforms() || edit.preedit().is_some() {
                    let display_edit: &TextEdit = match &display_edit_tmp {
                        Some(tmp) => tmp,
                        None => edit,
                    };
                    let display_starts = resolve_line_starts(&display_text, None);
                    let display_plan_owned = (display_starts.len() != plan.visible_line_count()).then(|| {
                        let disp_opts = GutterOptions { active_line: None, format_numbers: false, line_starts: None, ..gutter_opts };
                        GutterPlan::build_with_folds(
                            &display_text,
                            &display_text,
                            display_starts.len(),
                            style,
                            disp_opts,
                            None,
                            None,
                        )
                    });
                    let bounds_plan = display_plan_owned.as_ref().unwrap_or(&plan);
                    let collapsed_src = fold_map
                        .has_collapsed()
                        .then(|| (source_starts.unwrap_or(&[]), edit.text.len(), &plan));
                    project_display_line_fills(
                        &line_fills,
                        display_edit,
                        &display_starts,
                        display_text.len(),
                        collapsed_src,
                        bounds_plan,
                    )
                } else {
                    project_line_fills(&line_fills, source_starts.unwrap_or(&[]), edit.text.len(), &plan)
                }
            } else {
                Vec::new()
            };
            (plan, room_gaps, row_fills)
        } else {
            (GutterPlan::default(), Vec::new(), Vec::new())
        };

        if let Some(handle) = &self.surface.layout_handle {
            let (wrap_width, pending, confirmed) = if has_plan {
                (used_wrap_width, wrap_pending, wrap_confirmed)
            } else {
                let resolved = self.surface.resolve_wrap_width(
                    self.wrap,
                    gutter_slot.as_ref(),
                    site_key,
                    call_site_key,
                    source_line_count,
                    style,
                    self.gutter_width,
                    has_folds,
                );
                used_wrap_width = resolved.wrap_width;
                expected_gutter_w = resolved.expected_gutter_w;
                pad_x2 = resolved.pad_x2;
                (resolved.wrap_width, self.wrap && resolved.wrap_width.is_none(), resolved.confirmed)
            };
            let opts = CodeLayoutOptions {
                style, first_line: self.surface.first_line, pad_y, wrap_width,
                wrap_anywhere: self.wrap_anywhere, line_starts: None,
            };
            let settled = confirmed
                || (explicit_wrap_width.is_some() && handle.text_rect().is_some_and(|r| r[2].is_finite() && r[2] > 0.0));
            let query = SnapshotCacheQuery {
                source: &edit.text, text_probe, opts, word_break: rune::WordBreak::Normal, folds: fold_map, measure_rows: !pending, secure: is_secure,
            };
            handle.publish_or_reuse(query, settled, cached_snap.as_ref(), |folds| {
                let starts = CodeLayoutSnapshot::clone_line_starts_or(
                    cached_snap.as_ref(), owned_starts, || resolve_line_starts(&edit.text, None),
                );
                let bm = CodeLayoutSnapshot::clone_byte_map_for(cached_snap.as_ref(), fold_byte_map, &folds);
                CodeLayoutSnapshot::build_with_folds_inner(&edit.text, starts, folds, bm, opts, rune::WordBreak::Normal, !pending, is_secure)
            });
        }

        // Syntax highlighting spans (incrementally cached per model & revision) + user spans;
        // never pass secure plaintext into the shared highlight cache or bracket matcher.
        let (spans, syntax_pending) = if edit.is_secure() {
            (rune::SharedSpans::from_vec(std::mem::take(&mut self.surface.extra_spans)), None)
        } else {
            if !edit.text.is_empty()
                && (self.highlighter.is_some() || lang.is_some())
                && edit.certified_text_hash().is_none()
            {
                let _ = edit.certify_text_hash();
            }
            let active_line = active_line_for_syntax.unwrap_or_else(|| {
                let focus = edit.focus.min(edit.text.len());
                count_newlines(&edit.text.as_bytes()[..focus])
            });
            self.surface.take_merged_editor_spans(
                k,
                self.highlighter.as_ref(),
                self.highlight_key,
                lang,
                edit,
                active_line,
            )
        };
        let min_inner = self.surface.min_inner(line_px, pad_y);
        let focused = edit.focused;
        let bracket_pair = (self.highlight_matching_brackets
            && !disabled
            && !edit.is_secure()
            && !edit.is_composing()
            && edit.anchor == edit.focus)
            .then(|| find_matching_bracket(&edit.text, edit.focus))
            .flatten();

        let mut field = editor_input_spec(k, spec, style, ink, self.placeholder.clone(), hint)
            .dir(Direction::Ltr)
            .w_full()
            .min_h(min_inner)
            .reveal_caret_on_focus(self.reveal_caret_on_focus)
            .drag_selection(self.drag_selection)
            .accepts_text_drop(self.accepts_text_drop)
            .indent_with_tab(self.indent_with_tab)
            .spellcheck(self.spellcheck)
            .text_substitutions(rune::TextSubstitutions::NONE)
            .autocapitalize(rune::Autocapitalize::None)
            .autocorrect(false)
            .trailing_space_on_double_click(self.trailing_space_on_double_click)
            .multi_caret_click(self.multi_caret_click)
            .invalid(self.invalid)
            .read_only(self.read_only);
        field = name_field(
            field,
            self.surface.label.as_deref(),
            &self.placeholder,
            self.surface.description.as_deref(),
            disabled,
        );
        if !self.wrap {
            field = field.nowrap();
        } else {
            field = if self.wrap_anywhere { field.wrap_anywhere().wrap_greedy() } else { field.wrap_greedy() };
        }
        field = attach_layout_observer(
            field,
            self.wrap,
            gutter_slot,
            site_key,
            call_site_key,
            used_wrap_width,
            expected_gutter_w,
            pad_x2,
            consumed_wrap,
            self.surface.layout_handle.clone(),
        );
        field = spans.apply_to_el(field);
        let field_line_fills = if self.surface.line_fills_include_gutter { Vec::new() } else { line_fills };
        let text_decorations = std::mem::take(&mut self.surface.text_decorations);
        with_some!(field:
            (!fold_conceal.is_empty()).then_some(fold_conceal) => conceal,
            (!room_widgets.is_empty()).then_some(room_widgets) => line_widgets,
            (!field_line_fills.is_empty()).then_some(field_line_fills) => line_fills,
            (!text_decorations.is_empty()).then_some(text_decorations) => text_decorations,
            self.caret_color => caret_color,
            self.caret_blink => caret_blink,
            self.caret_style => caret_style,
            self.surface.selection_color => selection_color,
            self.surface.selection_style => selection_style,
        );
        if self.field_menu_disabled {
            field = field.without_field_menu();
        }

        // Paint-only caller highlights + matching bracket highlights (zero text reshaping).
        let mut text_highlights = std::mem::take(&mut self.surface.text_highlights);
        if let Some((open, close)) = bracket_pair {
            let bg = c.border_focus.alpha(if k.dark { 0.24 } else { 0.16 });
            let ring = c.border_focus.alpha(if k.dark { 0.55 } else { 0.45 });
            let r = k.radius_xs().min(2.0);
            text_highlights.push(
                TextHighlight::new(open..open + 1, bg).ring(ring, 1.0).pad(0.5).radius(r).vpad(0.0),
            );
            text_highlights.push(
                TextHighlight::new(close..close + 1, bg).ring(ring, 1.0).pad(0.5).radius(r).vpad(0.0),
            );
        }
        if !text_highlights.is_empty() {
            field = field.text_highlights(text_highlights);
        }

        let gutter_select = if !disabled && self.gutter_line_selection {
            self.lens.clone().map(|lens| EditorGutterSelect { lens, on_selection: self.on_selection.clone() })
        } else {
            None
        };

        // Attach interactive handlers when enabled.
        if !disabled {
            let edit_opts = EditOptions {
                indent: self.indent,
                indent_with_tab: self.indent_with_tab,
                handle_enter: self.handle_enter,
                auto_indent: self.auto_indent,
                auto_close_pairs: self.auto_close_pairs,
            };
            let read_only = self.read_only;
            let lens_for_key = self.lens.clone();
            let user_key = self.on_key;
            let change_for_key = self.on_change.clone();
            let sel_for_key = self.on_selection.clone();

            with_some!(field: self.lens => on_edit_handler, self.on_submit => on_submit_handler);
            let line_home_end = self.line_home_end;
            if let Some(lens) = lens_for_key {
                let composed = KeyHandler::from_erased(move |mut s, ev, tx| {
                    // Sync `line_home_end` lazily on Home/End instead of setting
                    // `El::line_home_end` (whose focus-sync override discards and re-measures
                    // the initial frame and every fresh `TextEdit` replacement).
                    if matches!(ev.key, rune::Key::Home | rune::Key::End)
                        && let Some(e) = lens.try_call(s.reborrow())
                        && e.line_home_end() != line_home_end
                    {
                        e.set_line_home_end(line_home_end);
                    }
                    if let Some(hook) = &user_key
                        && hook.call(s.reborrow(), ev, tx)
                    {
                        return true;
                    }
                    if read_only {
                        return false;
                    }
                    // `(content_revision, caret_stamp)` before the key, and whether it was handled.
                    // `handle_code_key` mutates only through `TextEdit` editing methods, so
                    // `content_revision()` detects text changes in O(1) without hashing the doc,
                    // and `caret_stamp()` tracks primary and secondary carets (including bidi
                    // affinity) with zero allocation in single-caret mode (and is skipped when no
                    // listener is registered).
                    let Some(((before_rev, before_sel), true)) = lens.try_call(s.reborrow()).map(|e| {
                        let before = (e.content_revision(), sel_for_key.is_some().then(|| e.caret_stamp()));
                        (before, handle_code_key(e, ev, edit_opts))
                    }) else {
                        return false;
                    };
                    let (text_changed, sel_changed) = lens.try_call(s.reborrow()).map_or((false, false), |e| {
                        (
                            e.content_revision() != before_rev,
                            before_sel.as_ref().is_some_and(|prev| !prev.same_carets(&e.caret_stamp())),
                        )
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
            let on_hover_offset = self.surface.on_hover_offset.take();
            with_some!(field:
                self.on_change => on_input_change_handler,
                self.on_selection => on_input_selection_handler,
                self.on_input_press => on_input_press_handler,
                self.on_paste => on_input_paste_handler,
                self.on_copy => on_input_copy_handler,
                self.on_secondary => on_secondary_press_local_handler,
                on_hover_offset => on_hover_offset_handler,
            );
            if let Some((build_menu, pick_menu)) = self.field_menu {
                field = field.field_menu_handler(build_menu, pick_menu);
            }
            with_some!(field: self.on_blur => on_focus_lost_handler, self.on_focus_change => on_focus_change_handler);
        }

        let content = build_surface_content(
            k,
            &self.surface,
            SurfaceBody {
                code_el: field,
                plan,
                style,
                pad_x,
                pad_y,
                min_inner,
                wrap: self.wrap,
                active_bg: (self.highlight_active_line && !disabled).then(|| active_line_bg(k)),
                row_fills,
                gutter_line_fills,
                explicit_gutter_width: self.gutter_width.is_some_and(|w| w.is_finite() && w > 0.0),
                stretch_body: false,
                editor_select: gutter_select,
                gutter_overlays: super::rooms::GutterOverlays { room_gaps, buttons: line_buttons },
                line_hover: on_line_hover.map(|cb| (site_key, cb)),
                disabled,
            },
        );

        let mut root = col().role("textbox").dir(Direction::Ltr).child(content);
        if let Some(k_id) = self.surface.key {
            root = root.key(k_id);
        }
        if let Some((pending_rev, step_seq)) = syntax_pending {
            let wake_key = rune::WakeKey::new(crate::syntax::hash_of((
                "code_editor::syntax_tick",
                site_key,
                pending_rev,
                step_seq,
            )));
            root = root.child(
                el().key(format!("syntax-tick-{pending_rev}-{step_seq}"))
                    .pin(Some(0.0), Some(0.0), None, None)
                    .size(0.0, 0.0)
                    .transition(rune::Transition::none())
                    .inert()
                    .a11y_hidden()
                    .on_layout_any(move |_, tx| {
                        tx.instant();
                        tx.wake_after_key(wake_key, std::time::Duration::ZERO);
                    })
                    .on_drawn_layout_handler(rune::LayoutHandler::any(|_, tx| tx.live_only()))
                    .on_unmount_any(move |tx| {
                        tx.cancel_wake(wake_key);
                        tx.live_only();
                    }),
            );
        }
        if !self.surface.plain && self.surface.internal_scroll {
            root = root.clip_rounded(k.field_metrics().radius);
        }
        root = match self.surface.width {
            Some(w) => root.w(w),
            None => root.w_full(),
        };
        field_shell(k, root, self.surface.plain, self.state, self.invalid, focused)
    }
}

/// Attaches wrap-width measurement and/or [`CodeLayoutHandle`] text-rect observation to a code text
/// element.
#[allow(clippy::too_many_arguments)]
pub(super) fn attach_layout_observer(
    el: El,
    wrap: bool,
    gutter_slot: Option<(Rc<RefCell<GutterCaches>>, Rc<()>)>,
    site_key: u64,
    call_site_key: u64,
    used_wrap_width: Option<f32>,
    expected_gutter_w: f32,
    pad_x2: f32,
    consumed_wrap: bool,
    layout_handle: Option<CodeLayoutHandle>,
) -> El {
    if wrap && let Some((slot, pass)) = gutter_slot {
        let mounted_pin = slot.borrow_mut().pin_wrap_width_for_call_site(site_key, call_site_key, pass);
        el.on_layout_any_exact(move |rect, tx| {
            let _keep_alive = &mounted_pin;
            let has_valid_width = rect[2].is_finite() && rect[2] > 0.0;
            let was_pending = if has_valid_width {
                slot.borrow_mut().record_wrap_width_for_call_site(
                    site_key,
                    call_site_key,
                    rect[2],
                    expected_gutter_w,
                    pad_x2,
                )
            } else {
                slot.borrow_mut().clear_wrap_width_for_call_site(site_key, call_site_key);
                false
            };
            let width_matches = has_valid_width && used_wrap_width.map(f32::to_bits) == Some(rect[2].to_bits());
            let needs_rebuild = consumed_wrap && has_valid_width && (was_pending || !width_matches);
            if let Some(handle) = &layout_handle {
                handle.record_text_rect(rect, width_matches);
            }
            if !needs_rebuild {
                tx.live_only();
            }
        })
    } else if let Some(h) = layout_handle {
        el.on_layout_any_exact(move |rect, tx| {
            let settled = !wrap || (rect[2].is_finite() && rect[2] > 0.0);
            h.record_text_rect(rect, settled);
            tx.live_only();
        })
    } else {
        el
    }
}

/// Inputs for assembling the shared code pane, optional line-number gutter, horizontal scroll
/// container, and vertical scroll viewport.
pub(super) struct SurfaceBody {
    pub(super) code_el: El,
    pub(super) plan: GutterPlan,
    pub(super) style: TextStyle,
    pub(super) pad_x: f32,
    pub(super) pad_y: f32,
    pub(super) min_inner: f32,
    pub(super) wrap: bool,
    pub(super) active_bg: Option<Color>,
    pub(super) row_fills: Vec<ProjectedRowFill>,
    pub(super) gutter_line_fills: Vec<GutterLineFill>,
    pub(super) explicit_gutter_width: bool,
    pub(super) stretch_body: bool,
    pub(super) editor_select: Option<EditorGutterSelect>,
    pub(super) gutter_overlays: super::rooms::GutterOverlays,
    pub(super) line_hover: Option<(u64, super::rooms::LineHoverFn)>,
    pub(super) disabled: bool,
}

/// Builds the shared code pane (with optional active-line band), optional horizontal scroll
/// viewport, optional line-number gutter, and vertical scroll wrapper.
pub(super) fn build_surface_content(k: &Kit, surface: &CodeSurfaceOpts, b: SurfaceBody) -> El {
    let mut code_pane = col().key("code-pane").dir(Direction::Ltr).py(b.pad_y).px(b.pad_x);
    if !b.wrap && surface.internal_scroll {
        code_pane = code_pane.w_full();
    }
    if let Some(bg) = b.active_bg {
        code_pane = code_pane.child(
            el().key("active-line")
                .pin(Some(0.0), Some(b.pad_y + b.plan.active_y), Some(0.0), None)
                .h(b.plan.active_h)
                .fill(bg)
                .motion(Spring::NONE)
                .motion_intent(MotionIntent::STEP),
        );
    }
    if !b.row_fills.is_empty() {
        for fill_el in build_code_pane_row_fills(&b.row_fills, b.pad_y, !surface.line_numbers) {
            code_pane = code_pane.child(fill_el);
        }
    }
    code_pane = code_pane.child(b.code_el);

    let bar_style = surface.resolve_bar_style(k);
    let code_slot = if b.wrap {
        code_pane.grow(1.0).shrink().min_w(0.0)
    } else if !surface.internal_scroll {
        code_pane.grow(1.0).shrink_by(0.0)
    } else {
        let x_vp = col().key("scroll-x").dir(Direction::Ltr).grow(1.0).shrink().min_w(0.0).scroll_x().child(code_pane);
        match bar_style {
            Some(s) => ScrollBar::scroll_bar_styled(x_vp, s.horizontal()),
            None => x_vp,
        }
    };

    let line_hover = b.line_hover.map(|(sk, cb)| (super::rooms::LineHitMap::from_plan(&b.plan), sk, cb));
    let mut body = row().key("body").dir(Direction::Ltr).w_full();
    body = if b.stretch_body { body.items_stretch() } else { body.items_start() };
    if surface.line_numbers {
        body = body.child(build_gutter(
            k,
            b.plan,
            b.style,
            b.pad_y,
            b.min_inner,
            b.active_bg,
            &b.row_fills,
            &b.gutter_line_fills,
            surface.on_fold_toggle.as_ref(),
            surface.fold_labels.as_ref(),
            super::gutter::GutterMarkersConfig {
                markers: &surface.markers,
                explicit_lanes: surface.gutter_marker_lanes,
                explicit_width: b.explicit_gutter_width,
                key_prefix: surface.key.as_deref(),
                on_press: surface.on_marker_press.as_ref(),
            },
            surface.on_gutter_press.as_ref(),
            b.editor_select,
            b.gutter_overlays,
            b.disabled,
        ));
    }
    body = body.child(code_slot);
    if let Some((hit, sk, cb)) = line_hover {
        body = super::rooms::attach_line_hover(body, hit, b.pad_y, sk, cb);
    }

    wrap_scroll_content(
        body,
        surface.internal_scroll,
        surface.height,
        surface.max_height,
        b.min_inner,
        b.style.line_px(),
        b.pad_y,
        bar_style,
        surface.layout_handle.as_ref(),
    )
}

/// Wraps `body` in a vertical scroll viewport (with optional scroll bar) when `internal_scroll` is
/// enabled and `height` or `max_height` is specified; otherwise sets its minimum height directly.
#[allow(clippy::too_many_arguments)]
fn wrap_scroll_content(
    body: El,
    internal_scroll: bool,
    height: Option<f32>,
    max_height: Option<f32>,
    min_inner: f32,
    line_px: f32,
    pad_y: f32,
    bar_style: Option<ScrollBarStyle>,
    layout_handle: Option<&CodeLayoutHandle>,
) -> El {
    if !internal_scroll {
        return body.min_h(min_inner + 2.0 * pad_y);
    }
    let floor = line_px + 2.0 * pad_y;
    let vp = match (height, max_height) {
        (Some(h), _) => col().key("scroll").dir(Direction::Ltr).w_full().h(h.max(floor)),
        (None, Some(h)) => {
            let max_h = h.max(floor);
            col()
                .key("scroll")
                .dir(Direction::Ltr)
                .w_full()
                .shrink()
                .min_h((min_inner + 2.0 * pad_y).min(max_h))
                .max_h(max_h)
        }
        (None, None) => return body.min_h(min_inner + 2.0 * pad_y),
    };
    let mut vp = vp.scroll(ScrollSpec { stick_bottom: false }).child(body);
    if let Some(handle) = layout_handle {
        let h = handle.clone();
        vp = vp.chain_scroll_offset(move |pos: ScrollPos| {
            h.set_scroll_offset(pos.offset);
        });
    }
    match bar_style {
        Some(s) => ScrollBar::scroll_bar_styled(vp, s),
        None => vp,
    }
}
