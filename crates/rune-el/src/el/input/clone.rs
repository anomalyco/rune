//! Copy-on-write cloning and ownership helpers for [`InputSpec`].
//!
//! Non-secure snapshots share their [`SharedBox<TextEdit>`] across borrowed `memo`/`region`
//! flattening so `edit.text`'s allocation address, certified hash, and paragraph edit hint stay
//! intact while per-node flags (`read_only`, `local_only`, ink colors, handlers) remain owned by
//! each `Box<InputSpec>`. Secure snapshots (direct, `self.secure`, or inherited `in_secure`)
//! always detach into a fresh `SharedBox<TextEdit>` so `TextEdit::drop` wipes each copy
//! immediately on drop.

use crate::cold::SharedBox;

use super::{InputSpec, WritingTools};

impl InputSpec {
    /// Whether `self.edit`'s backing `SharedBox<TextEdit>` has no other strong or weak owners.
    #[inline]
    #[doc(hidden)]
    pub fn is_edit_unique(&self) -> bool {
        self.edit.strong_count() == 1 && self.edit.weak_count() == 0
    }

    /// Ensures `self.edit` is uniquely owned, allocating a fresh `TextEdit` copy only when shared.
    #[inline]
    #[doc(hidden)]
    pub fn detach_edit(&mut self) {
        if !self.is_edit_unique() {
            self.edit = SharedBox::new((*self.edit).clone());
        }
    }

    /// Clones this `InputSpec`, sharing the detached `TextEdit` snapshot when neither the spec nor
    /// its enclosing flatten context (`in_secure`) is secure, and deep-cloning it otherwise. When
    /// `in_secure` is `true`, preserves `secure = true` on the returned spec so subsequent clones
    /// stay detached and `recycle_box` / `reset_for_pool` drop and wipe it instead of pooling it.
    #[allow(clippy::clone_on_copy)]
    #[doc(hidden)]
    pub fn clone_for_flatten(&self, in_secure: bool) -> Self {
        let Self {
            animate_layout,
            edit,
            placeholder,
            placeholder_color,
            placeholder_style,
            caret,
            selection,
            single_line,
            input_budget,
            placeholder_inked,
            caret_inked,
            caret_blink,
            caret_style,
            selection_inked,
            model_flags,
            revealed_override,
            line_home_end_override,
            return_inserts_newline_override,
            concealed_override,
            replacements_override,
            byte_order_override,
            viewport_text_fill,
            decorations,
            decorations_with_preedit,
            decoration_strikes,
            decoration_double_strikes,
            decoration_double_underlines,
            decoration_overlines,
            decoration_lines,
            decoration_span_boxes,
            highlights,
            line_fills,
            line_widgets,
            line_layouts,
            no_wrap_ranges,
            span_styles,
            rich_style,
            code_block_style,
            inline_code_box,
            pill_icon,
            pill_image,
            pill_inline_image,
            pill_style,
            pill_copy_text,
            on_pill_press,
            on_pill_secondary,
            on_input_press,
            access,
            submit,
            key,
            change,
            selection_change,
            paste,
            copy,
            adaptive_glyph,
            field_menu,
            field_menu_disabled,
            spellcheck,
            spellcheck_skip,
            reveal_caret_on_focus,
            select_all_on_focus,
            drag_selection,
            accepts_text_drop,
            indent_with_tab,
            coalesce_edits,
            multi_caret_click,
            read_only,
            selectable,
            local_only,
            secure,
            selection_style,
            input_mode,
            enter_key_hint,
            autofill,
            autocapitalize,
            autocorrect,
            private_input,
            writing_tools,
            substitutions_override,
            text_replacements,
            geometry,
        } = self;
        let secure = in_secure || *secure;
        let is_secure = secure || edit.is_secure();
        let edit = if is_secure {
            SharedBox::new((**edit).clone())
        } else {
            edit.clone()
        };
        Self {
            animate_layout: *animate_layout,
            edit,
            placeholder: placeholder.clone(),
            placeholder_color: *placeholder_color,
            placeholder_style: placeholder_style.clone(),
            caret: *caret,
            selection: *selection,
            single_line: *single_line,
            input_budget: input_budget.clone(),
            placeholder_inked: *placeholder_inked,
            caret_inked: *caret_inked,
            caret_blink: *caret_blink,
            caret_style: caret_style.clone(),
            selection_inked: *selection_inked,
            model_flags: model_flags.clone(),
            revealed_override: *revealed_override,
            line_home_end_override: *line_home_end_override,
            return_inserts_newline_override: *return_inserts_newline_override,
            concealed_override: concealed_override.clone(),
            replacements_override: replacements_override.clone(),
            byte_order_override: *byte_order_override,
            viewport_text_fill: *viewport_text_fill,
            decorations: decorations.clone(),
            decorations_with_preedit: *decorations_with_preedit,
            decoration_strikes: decoration_strikes.clone(),
            decoration_double_strikes: decoration_double_strikes.clone(),
            decoration_double_underlines: decoration_double_underlines.clone(),
            decoration_overlines: decoration_overlines.clone(),
            decoration_lines: decoration_lines.clone(),
            decoration_span_boxes: decoration_span_boxes.clone(),
            highlights: highlights.clone(),
            line_fills: line_fills.clone(),
            line_widgets: line_widgets.clone(),
            line_layouts: line_layouts.clone(),
            no_wrap_ranges: no_wrap_ranges.clone(),
            span_styles: span_styles.clone(),
            rich_style: rich_style.clone(),
            code_block_style: code_block_style.clone(),
            inline_code_box: *inline_code_box,
            pill_icon: pill_icon.clone(),
            pill_image: pill_image.clone(),
            pill_inline_image: pill_inline_image.clone(),
            pill_style: pill_style.clone(),
            pill_copy_text: pill_copy_text.clone(),
            on_pill_press: on_pill_press.clone(),
            on_pill_secondary: on_pill_secondary.clone(),
            on_input_press: on_input_press.clone(),
            access: access.clone(),
            submit: submit.clone(),
            key: key.clone(),
            change: change.clone(),
            selection_change: selection_change.clone(),
            paste: paste.clone(),
            copy: copy.clone(),
            adaptive_glyph: if is_secure {
                None
            } else {
                adaptive_glyph.clone()
            },
            field_menu: field_menu.clone(),
            field_menu_disabled: *field_menu_disabled,
            spellcheck: *spellcheck,
            spellcheck_skip: spellcheck_skip.clone(),
            reveal_caret_on_focus: *reveal_caret_on_focus,
            select_all_on_focus: *select_all_on_focus,
            drag_selection: *drag_selection,
            accepts_text_drop: *accepts_text_drop,
            indent_with_tab: *indent_with_tab,
            coalesce_edits: *coalesce_edits,
            multi_caret_click: *multi_caret_click,
            read_only: *read_only,
            selectable: *selectable,
            local_only: *local_only,
            secure,
            selection_style: selection_style.clone(),
            input_mode: *input_mode,
            enter_key_hint: *enter_key_hint,
            autofill: *autofill,
            autocapitalize: *autocapitalize,
            autocorrect: *autocorrect,
            private_input: *private_input,
            writing_tools: if is_secure {
                WritingTools::None
            } else {
                *writing_tools
            },
            substitutions_override: substitutions_override.clone(),
            text_replacements: text_replacements.clone(),
            geometry: geometry.clone(),
        }
    }
}

impl Clone for InputSpec {
    #[inline]
    fn clone(&self) -> Self {
        self.clone_for_flatten(false)
    }
}
