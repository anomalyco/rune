//! Macro-generated property getters, setters, pushers, and clearers on [`Node`].

#![forbid(unsafe_code)]

use crate::geometry::{Affine, Rect};
use crate::roles::{
    Action, AriaCurrent, AutoComplete, Color, CustomAction, HasPopup, Invalid, ListStyle, Live,
    Orientation, Role, SortDirection, TextAlign, TextDecoration, TextDirection, TextSelection,
    Toggled, VerticalOffset,
};

use super::{ActionMask, Node, NodeFlags, NodeId, NodeMore, TextRunData, TreeId, push_boxed_slice};

macro_rules! node_flag_methods {
    ($(($bit:ident, $getter:ident, $setter:ident, $clearer:ident)),* $(,)?) => {
        impl Node {
            $(
                #[inline]
                pub fn $getter(&self) -> bool {
                    self.flags.has(NodeFlags::$bit)
                }
                #[inline]
                pub fn $setter(&mut self) {
                    self.flags.set(NodeFlags::$bit);
                }
                #[inline]
                pub fn $clearer(&mut self) {
                    self.flags.clear(NodeFlags::$bit);
                }
            )*
        }
    };
}

macro_rules! more_copy_methods {
    ($(($field:ident, $ty:ty, $getter:ident, $setter:ident, $clearer:ident)),* $(,)?) => {
        impl Node {
            $(
                #[inline]
                pub fn $getter(&self) -> Option<$ty> {
                    self.more.as_deref().and_then(|m| m.$field)
                }
                #[inline]
                pub fn $setter(&mut self, value: $ty) {
                    self.more_mut().$field = Some(value);
                }
                #[inline]
                pub fn $clearer(&mut self) {
                    if let Some(m) = self.more.as_deref_mut() {
                        m.$field = None;
                    }
                }
            )*
        }
    };
}

macro_rules! more_str_methods {
    ($(($field:ident, $getter:ident, $setter:ident, $clearer:ident)),* $(,)?) => {
        impl Node {
            $(
                #[inline]
                pub fn $getter(&self) -> Option<&str> {
                    self.more.as_deref().and_then(|m| m.$field.as_deref())
                }
                #[inline]
                pub fn $setter(&mut self, value: impl Into<Box<str>>) {
                    self.more_mut().$field = Some(value.into());
                }
                #[inline]
                pub fn $clearer(&mut self) {
                    if let Some(m) = self.more.as_deref_mut() {
                        m.$field = None;
                    }
                }
            )*
        }
    };
}

macro_rules! more_id_slice_methods {
    ($(($field:ident, $getter:ident, $setter:ident, $pusher:ident, $clearer:ident)),* $(,)?) => {
        impl Node {
            $(
                #[inline]
                pub fn $getter(&self) -> &[NodeId] {
                    self.more.as_deref().map_or(&[], |m| &m.$field)
                }
                #[inline]
                pub fn $setter(&mut self, value: impl Into<Box<[NodeId]>>) {
                    let slice = value.into();
                    if slice.is_empty() {
                        if let Some(m) = self.more.as_deref_mut() {
                            m.$field = Box::default();
                        }
                    } else {
                        self.more_mut().$field = slice;
                    }
                }
                #[inline]
                pub fn $pusher(&mut self, item: NodeId) {
                    push_boxed_slice(&mut self.more_mut().$field, item);
                }
                #[inline]
                pub fn $clearer(&mut self) {
                    if let Some(m) = self.more.as_deref_mut() {
                        m.$field = Box::default();
                    }
                }
            )*
        }
    };
}

impl Node {
    #[inline]
    pub fn new(role: Role) -> Self {
        Self {
            role,
            ..Self::default()
        }
    }

    #[inline]
    fn more_mut(&mut self) -> &mut NodeMore {
        self.more.get_or_insert_with(|| Box::new(NodeMore::default()))
    }

    #[inline]
    fn text_run_mut(&mut self) -> &mut TextRunData {
        self.text_run
            .get_or_insert_with(|| Box::new(TextRunData::default()))
    }

    #[inline]
    pub(crate) fn more_ref(&self) -> Option<&NodeMore> {
        self.more.as_deref()
    }

    #[inline]
    pub(crate) fn text_run_ref(&self) -> Option<&TextRunData> {
        self.text_run.as_deref()
    }

    #[inline]
    pub fn role(&self) -> Role {
        self.role
    }

    #[inline]
    pub fn set_role(&mut self, value: Role) {
        self.role = value;
    }

    #[inline]
    pub fn flags(&self) -> NodeFlags {
        self.flags
    }

    #[inline]
    pub fn action_mask(&self) -> ActionMask {
        self.actions
    }

    #[inline]
    pub fn child_action_mask(&self) -> ActionMask {
        self.child_actions
    }

    #[inline]
    pub fn supports_action(&self, action: Action) -> bool {
        self.actions.contains(action)
    }

    #[inline]
    pub fn add_action(&mut self, action: Action) {
        self.actions.insert(action);
    }

    #[inline]
    pub fn remove_action(&mut self, action: Action) {
        self.actions.remove(action);
    }

    #[inline]
    pub fn clear_actions(&mut self) {
        self.actions = ActionMask(0);
    }

    #[inline]
    pub fn child_supports_action(&self, action: Action) -> bool {
        self.child_actions.contains(action)
    }

    #[inline]
    pub fn add_child_action(&mut self, action: Action) {
        self.child_actions.insert(action);
    }

    #[inline]
    pub fn remove_child_action(&mut self, action: Action) {
        self.child_actions.remove(action);
    }

    #[inline]
    pub fn clear_child_actions(&mut self) {
        self.child_actions = ActionMask(0);
    }

    // Inline core properties
    #[inline]
    pub fn children(&self) -> &[NodeId] {
        &self.children
    }

    #[inline]
    pub fn set_children(&mut self, value: impl Into<Box<[NodeId]>>) {
        self.children = value.into();
    }

    #[inline]
    pub fn push_child(&mut self, item: NodeId) {
        push_boxed_slice(&mut self.children, item);
    }

    #[inline]
    pub fn clear_children(&mut self) {
        self.children = Box::default();
    }

    #[inline]
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    #[inline]
    pub fn set_label(&mut self, value: impl Into<Box<str>>) {
        self.label = Some(value.into());
    }

    #[inline]
    pub fn clear_label(&mut self) {
        self.label = None;
    }

    #[inline]
    pub fn value(&self) -> Option<&str> {
        self.value.as_deref()
    }

    #[inline]
    pub fn set_value(&mut self, value: impl Into<Box<str>>) {
        self.value = Some(value.into());
    }

    #[inline]
    pub fn clear_value(&mut self) {
        self.value = None;
    }

    #[inline]
    pub fn bounds(&self) -> Option<Rect> {
        self.flags.has(NodeFlags::HAS_BOUNDS).then_some(self.bounds)
    }

    #[inline]
    pub fn set_bounds(&mut self, value: Rect) {
        self.bounds = value;
        self.flags.set(NodeFlags::HAS_BOUNDS);
    }

    #[inline]
    pub fn clear_bounds(&mut self) {
        self.flags.clear(NodeFlags::HAS_BOUNDS);
        self.bounds = Rect::ZERO;
    }

    // Packed tri-state booleans
    #[inline]
    pub fn is_expanded(&self) -> Option<bool> {
        self.flags
            .has(NodeFlags::EXPANDED_SET)
            .then_some(self.flags.has(NodeFlags::EXPANDED_VAL))
    }

    #[inline]
    pub fn set_expanded(&mut self, value: bool) {
        self.flags.set(NodeFlags::EXPANDED_SET);
        if value {
            self.flags.set(NodeFlags::EXPANDED_VAL);
        } else {
            self.flags.clear(NodeFlags::EXPANDED_VAL);
        }
    }

    #[inline]
    pub fn clear_expanded(&mut self) {
        self.flags.clear(NodeFlags::EXPANDED_SET | NodeFlags::EXPANDED_VAL);
    }

    #[inline]
    pub fn is_selected(&self) -> Option<bool> {
        self.flags
            .has(NodeFlags::SELECTED_SET)
            .then_some(self.flags.has(NodeFlags::SELECTED_VAL))
    }

    #[inline]
    pub fn set_selected(&mut self, value: bool) {
        self.flags.set(NodeFlags::SELECTED_SET);
        if value {
            self.flags.set(NodeFlags::SELECTED_VAL);
        } else {
            self.flags.clear(NodeFlags::SELECTED_VAL);
        }
    }

    #[inline]
    pub fn clear_selected(&mut self) {
        self.flags.clear(NodeFlags::SELECTED_SET | NodeFlags::SELECTED_VAL);
    }

    // Text-run properties
    #[inline]
    pub fn character_lengths(&self) -> &[u8] {
        self.text_run.as_deref().map_or(&[], |t| &t.character_lengths)
    }

    #[inline]
    pub fn set_character_lengths(&mut self, value: impl Into<Box<[u8]>>) {
        let slice = value.into();
        if slice.is_empty() {
            if let Some(t) = self.text_run.as_deref_mut() {
                t.character_lengths = Box::default();
            }
        } else {
            self.text_run_mut().character_lengths = slice;
        }
    }

    #[inline]
    pub fn clear_character_lengths(&mut self) {
        if let Some(t) = self.text_run.as_deref_mut() {
            t.character_lengths = Box::default();
        }
    }

    #[inline]
    pub fn word_starts(&self) -> &[u8] {
        self.text_run.as_deref().map_or(&[], |t| &t.word_starts)
    }

    #[inline]
    pub fn set_word_starts(&mut self, value: impl Into<Box<[u8]>>) {
        let slice = value.into();
        if slice.is_empty() {
            if let Some(t) = self.text_run.as_deref_mut() {
                t.word_starts = Box::default();
            }
        } else {
            self.text_run_mut().word_starts = slice;
        }
    }

    #[inline]
    pub fn clear_word_starts(&mut self) {
        if let Some(t) = self.text_run.as_deref_mut() {
            t.word_starts = Box::default();
        }
    }

    #[inline]
    pub fn character_positions(&self) -> Option<&[f32]> {
        self.text_run
            .as_deref()
            .and_then(|t| t.character_positions.as_deref())
    }

    #[inline]
    pub fn set_character_positions(&mut self, value: impl Into<Box<[f32]>>) {
        self.text_run_mut().character_positions = Some(value.into());
    }

    #[inline]
    pub fn clear_character_positions(&mut self) {
        if let Some(t) = self.text_run.as_deref_mut() {
            t.character_positions = None;
        }
    }

    #[inline]
    pub fn character_widths(&self) -> Option<&[f32]> {
        self.text_run
            .as_deref()
            .and_then(|t| t.character_widths.as_deref())
    }

    #[inline]
    pub fn set_character_widths(&mut self, value: impl Into<Box<[f32]>>) {
        self.text_run_mut().character_widths = Some(value.into());
    }

    #[inline]
    pub fn clear_character_widths(&mut self) {
        if let Some(t) = self.text_run.as_deref_mut() {
            t.character_widths = None;
        }
    }

    #[inline]
    pub fn next_on_line(&self) -> Option<NodeId> {
        self.text_run.as_deref().and_then(|t| t.next_on_line)
    }

    #[inline]
    pub fn set_next_on_line(&mut self, value: NodeId) {
        self.text_run_mut().next_on_line = Some(value);
    }

    #[inline]
    pub fn clear_next_on_line(&mut self) {
        if let Some(t) = self.text_run.as_deref_mut() {
            t.next_on_line = None;
        }
    }

    #[inline]
    pub fn previous_on_line(&self) -> Option<NodeId> {
        self.text_run.as_deref().and_then(|t| t.previous_on_line)
    }

    #[inline]
    pub fn set_previous_on_line(&mut self, value: NodeId) {
        self.text_run_mut().previous_on_line = Some(value);
    }

    #[inline]
    pub fn clear_previous_on_line(&mut self) {
        if let Some(t) = self.text_run.as_deref_mut() {
            t.previous_on_line = None;
        }
    }

    // Ref-returning rare properties (matching AccessKit signatures)
    #[inline]
    pub fn transform(&self) -> Option<&Affine> {
        self.more.as_deref().and_then(|m| m.transform.as_ref())
    }

    #[inline]
    pub fn set_transform(&mut self, value: impl Into<Affine>) {
        self.more_mut().transform = Some(value.into());
    }

    #[inline]
    pub fn clear_transform(&mut self) {
        if let Some(m) = self.more.as_deref_mut() {
            m.transform = None;
        }
    }

    #[inline]
    pub fn text_selection(&self) -> Option<&TextSelection> {
        self.more.as_deref().and_then(|m| m.text_selection.as_ref())
    }

    #[inline]
    pub fn set_text_selection(&mut self, value: TextSelection) {
        self.more_mut().text_selection = Some(value);
    }

    #[inline]
    pub fn clear_text_selection(&mut self) {
        if let Some(m) = self.more.as_deref_mut() {
            m.text_selection = None;
        }
    }

    #[inline]
    pub fn custom_actions(&self) -> &[CustomAction] {
        self.more.as_deref().map_or(&[], |m| &m.custom_actions)
    }

    #[inline]
    pub fn set_custom_actions(&mut self, value: impl Into<Box<[CustomAction]>>) {
        let slice = value.into();
        if slice.is_empty() {
            if let Some(m) = self.more.as_deref_mut() {
                m.custom_actions = Box::default();
            }
        } else {
            self.more_mut().custom_actions = slice;
        }
    }

    #[inline]
    pub fn push_custom_action(&mut self, item: CustomAction) {
        push_boxed_slice(&mut self.more_mut().custom_actions, item);
    }

    #[inline]
    pub fn clear_custom_actions(&mut self) {
        if let Some(m) = self.more.as_deref_mut() {
            m.custom_actions = Box::default();
        }
    }
}

node_flag_methods! {
    (HIDDEN, is_hidden, set_hidden, clear_hidden),
    (MULTISELECTABLE, is_multiselectable, set_multiselectable, clear_multiselectable),
    (REQUIRED, is_required, set_required, clear_required),
    (VISITED, is_visited, set_visited, clear_visited),
    (BUSY, is_busy, set_busy, clear_busy),
    (LIVE_ATOMIC, is_live_atomic, set_live_atomic, clear_live_atomic),
    (MODAL, is_modal, set_modal, clear_modal),
    (TOUCH_TRANSPARENT, is_touch_transparent, set_touch_transparent, clear_touch_transparent),
    (READ_ONLY, is_read_only, set_read_only, clear_read_only),
    (DISABLED, is_disabled, set_disabled, clear_disabled),
    (ITALIC, is_italic, set_italic, clear_italic),
    (CLIPS_CHILDREN, clips_children, set_clips_children, clear_clips_children),
    (LINE_BREAKING_OBJECT, is_line_breaking_object, set_is_line_breaking_object, clear_is_line_breaking_object),
    (PAGE_BREAKING_OBJECT, is_page_breaking_object, set_is_page_breaking_object, clear_is_page_breaking_object),
    (SPELLING_ERROR, is_spelling_error, set_is_spelling_error, clear_is_spelling_error),
    (GRAMMAR_ERROR, is_grammar_error, set_is_grammar_error, clear_is_grammar_error),
    (SEARCH_MATCH, is_search_match, set_is_search_match, clear_is_search_match),
    (SUGGESTION, is_suggestion, set_is_suggestion, clear_is_suggestion),
}

more_id_slice_methods! {
    (controls, controls, set_controls, push_controlled, clear_controls),
    (details, details, set_details, push_detail, clear_details),
    (described_by, described_by, set_described_by, push_described_by, clear_described_by),
    (flow_to, flow_to, set_flow_to, push_flow_to, clear_flow_to),
    (labelled_by, labelled_by, set_labelled_by, push_labelled_by, clear_labelled_by),
    (owns, owns, set_owns, push_owned, clear_owns),
    (radio_group, radio_group, set_radio_group, push_to_radio_group, clear_radio_group),
}

more_str_methods! {
    (description, description, set_description, clear_description),
    (access_key, access_key, set_access_key, clear_access_key),
    (author_id, author_id, set_author_id, clear_author_id),
    (class_name, class_name, set_class_name, clear_class_name),
    (font_family, font_family, set_font_family, clear_font_family),
    (html_id, html_id, set_html_id, clear_html_id),
    (html_tag, html_tag, set_html_tag, clear_html_tag),
    (inner_html, inner_html, set_inner_html, clear_inner_html),
    (keyboard_shortcut, keyboard_shortcut, set_keyboard_shortcut, clear_keyboard_shortcut),
    (language, language, set_language, clear_language),
    (placeholder, placeholder, set_placeholder, clear_placeholder),
    (role_description, role_description, set_role_description, clear_role_description),
    (state_description, state_description, set_state_description, clear_state_description),
    (tooltip, tooltip, set_tooltip, clear_tooltip),
    (url, url, set_url, clear_url),
    (row_index_text, row_index_text, set_row_index_text, clear_row_index_text),
    (column_index_text, column_index_text, set_column_index_text, clear_column_index_text),
    (braille_label, braille_label, set_braille_label, clear_braille_label),
    (braille_role_description, braille_role_description, set_braille_role_description, clear_braille_role_description),
}

more_copy_methods! {
    (active_descendant, NodeId, active_descendant, set_active_descendant, clear_active_descendant),
    (error_message, NodeId, error_message, set_error_message, clear_error_message),
    (in_page_link_target, NodeId, in_page_link_target, set_in_page_link_target, clear_in_page_link_target),
    (member_of, NodeId, member_of, set_member_of, clear_member_of),
    (popup_for, NodeId, popup_for, set_popup_for, clear_popup_for),
    (scroll_x, f64, scroll_x, set_scroll_x, clear_scroll_x),
    (scroll_x_min, f64, scroll_x_min, set_scroll_x_min, clear_scroll_x_min),
    (scroll_x_max, f64, scroll_x_max, set_scroll_x_max, clear_scroll_x_max),
    (scroll_y, f64, scroll_y, set_scroll_y, clear_scroll_y),
    (scroll_y_min, f64, scroll_y_min, set_scroll_y_min, clear_scroll_y_min),
    (scroll_y_max, f64, scroll_y_max, set_scroll_y_max, clear_scroll_y_max),
    (numeric_value, f64, numeric_value, set_numeric_value, clear_numeric_value),
    (min_numeric_value, f64, min_numeric_value, set_min_numeric_value, clear_min_numeric_value),
    (max_numeric_value, f64, max_numeric_value, set_max_numeric_value, clear_max_numeric_value),
    (numeric_value_step, f64, numeric_value_step, set_numeric_value_step, clear_numeric_value_step),
    (numeric_value_jump, f64, numeric_value_jump, set_numeric_value_jump, clear_numeric_value_jump),
    (font_size, f32, font_size, set_font_size, clear_font_size),
    (font_weight, f32, font_weight, set_font_weight, clear_font_weight),
    (row_count, usize, row_count, set_row_count, clear_row_count),
    (column_count, usize, column_count, set_column_count, clear_column_count),
    (row_index, usize, row_index, set_row_index, clear_row_index),
    (column_index, usize, column_index, set_column_index, clear_column_index),
    (row_span, usize, row_span, set_row_span, clear_row_span),
    (column_span, usize, column_span, set_column_span, clear_column_span),
    (level, usize, level, set_level, clear_level),
    (size_of_set, usize, size_of_set, set_size_of_set, clear_size_of_set),
    (position_in_set, usize, position_in_set, set_position_in_set, clear_position_in_set),
    (color_value, Color, color_value, set_color_value, clear_color_value),
    (background_color, Color, background_color, set_background_color, clear_background_color),
    (foreground_color, Color, foreground_color, set_foreground_color, clear_foreground_color),
    (overline, TextDecoration, overline, set_overline, clear_overline),
    (strikethrough, TextDecoration, strikethrough, set_strikethrough, clear_strikethrough),
    (underline, TextDecoration, underline, set_underline, clear_underline),
    (invalid, Invalid, invalid, set_invalid, clear_invalid),
    (toggled, Toggled, toggled, set_toggled, clear_toggled),
    (live, Live, live, set_live, clear_live),
    (text_direction, TextDirection, text_direction, set_text_direction, clear_text_direction),
    (orientation, Orientation, orientation, set_orientation, clear_orientation),
    (sort_direction, SortDirection, sort_direction, set_sort_direction, clear_sort_direction),
    (aria_current, AriaCurrent, aria_current, set_aria_current, clear_aria_current),
    (auto_complete, AutoComplete, auto_complete, set_auto_complete, clear_auto_complete),
    (has_popup, HasPopup, has_popup, set_has_popup, clear_has_popup),
    (list_style, ListStyle, list_style, set_list_style, clear_list_style),
    (text_align, TextAlign, text_align, set_text_align, clear_text_align),
    (vertical_offset, VerticalOffset, vertical_offset, set_vertical_offset, clear_vertical_offset),
    (tree_id, TreeId, tree_id, set_tree_id, clear_tree_id),
}
