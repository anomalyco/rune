//! Macro-generated property getters, setters, pushers, and clearers on [`Node`].

#![forbid(unsafe_code)]

use crate::geometry::{Affine, Rect};
use crate::roles::{
    Action, AriaCurrent, AutoComplete, CustomAction, HasPopup, Invalid, ListStyle, Live,
    Orientation, Role, SortDirection, TextDirection, TextSelection, Toggled,
};

use super::{ActionMask, Node, NodeFlags, NodeId, NodeMore, TextRunData, TreeId};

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

macro_rules! rare_str_methods {
    ($(($field:ident, $getter:ident, $setter:ident, $clearer:ident)),* $(,)?) => {
        impl Node {
            $(
                #[inline]
                pub fn $getter(&self) -> Option<&str> {
                    self.more
                        .as_deref()
                        .and_then(|m| m.rare_strings.as_deref())
                        .and_then(|r| r.$field.as_deref())
                }
                #[inline]
                pub fn $setter(&mut self, value: impl Into<Box<str>>) {
                    self.more_mut()
                        .rare_strings
                        .get_or_insert_default()
                        .$field = Some(value.into());
                }
                #[inline]
                pub fn $clearer(&mut self) {
                    if let Some(m) = self.more.as_deref_mut() {
                        let empty = if let Some(r) = m.rare_strings.as_deref_mut() {
                            r.$field = None;
                            r.is_empty()
                        } else {
                            false
                        };
                        if empty {
                            m.rare_strings = None;
                        }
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
                pub fn $setter(&mut self, value: impl Into<Vec<NodeId>>) {
                    let vec = value.into();
                    if vec.is_empty() {
                        if let Some(m) = self.more.as_deref_mut() {
                            m.$field.clear();
                        }
                    } else {
                        self.more_mut().$field = vec;
                    }
                }
                #[inline]
                pub fn $pusher(&mut self, item: NodeId) {
                    self.more_mut().$field.push(item);
                }
                #[inline]
                pub fn $clearer(&mut self) {
                    if let Some(m) = self.more.as_deref_mut() {
                        m.$field.clear();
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

    // Inline core properties
    #[inline]
    pub fn children(&self) -> &[NodeId] {
        &self.children
    }

    #[inline]
    pub fn set_children(&mut self, value: impl Into<Vec<NodeId>>) {
        self.children = value.into();
    }

    #[inline]
    pub fn push_child(&mut self, item: NodeId) {
        self.children.push(item);
    }

    #[inline]
    pub fn clear_children(&mut self) {
        self.children.clear();
    }

    #[inline]
    pub fn text_direction(&self) -> Option<TextDirection> {
        self.text_direction
    }

    #[inline]
    pub fn set_text_direction(&mut self, value: TextDirection) {
        self.text_direction = Some(value);
    }

    #[inline]
    pub fn clear_text_direction(&mut self) {
        self.text_direction = None;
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

    // Ref-returning rare properties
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
    pub fn set_custom_actions(&mut self, value: impl Into<Vec<CustomAction>>) {
        let vec = value.into();
        if vec.is_empty() {
            if let Some(m) = self.more.as_deref_mut() {
                m.custom_actions.clear();
            }
        } else {
            self.more_mut().custom_actions = vec;
        }
    }

    #[inline]
    pub fn push_custom_action(&mut self, item: CustomAction) {
        self.more_mut().custom_actions.push(item);
    }

    #[inline]
    pub fn clear_custom_actions(&mut self) {
        if let Some(m) = self.more.as_deref_mut() {
            m.custom_actions.clear();
        }
    }
}

node_flag_methods! {
    (HIDDEN, is_hidden, set_hidden, clear_hidden),
    (MULTISELECTABLE, is_multiselectable, set_multiselectable, clear_multiselectable),
    (REQUIRED, is_required, set_required, clear_required),
    (BUSY, is_busy, set_busy, clear_busy),
    (MODAL, is_modal, set_modal, clear_modal),
    (READ_ONLY, is_read_only, set_read_only, clear_read_only),
    (DISABLED, is_disabled, set_disabled, clear_disabled),
    (CLIPS_CHILDREN, clips_children, set_clips_children, clear_clips_children),
    (SPELLING_ERROR, is_spelling_error, set_is_spelling_error, clear_is_spelling_error),
    (HIGHLIGHTED, is_highlighted, set_is_highlighted, clear_is_highlighted),
    (MULTILINE, is_multiline, set_multiline, clear_multiline),
    (TEXT_RUNS_SUPPRESSED, is_text_runs_suppressed, set_text_runs_suppressed, clear_text_runs_suppressed),
}

more_id_slice_methods! {
    (controls, controls, set_controls, push_controlled, clear_controls),
    (labelled_by, labelled_by, set_labelled_by, push_labelled_by, clear_labelled_by),
    (owns, owns, set_owns, push_owned, clear_owns),
}

more_str_methods! {
    (description, description, set_description, clear_description),
    (author_id, author_id, set_author_id, clear_author_id),
    (class_name, class_name, set_class_name, clear_class_name),
    (placeholder, placeholder, set_placeholder, clear_placeholder),
    (url, url, set_url, clear_url),
}

rare_str_methods! {
    (keyboard_shortcut, keyboard_shortcut, set_keyboard_shortcut, clear_keyboard_shortcut),
    (language, language, set_language, clear_language),
    (role_description, role_description, set_role_description, clear_role_description),
}

more_copy_methods! {
    (active_descendant, NodeId, active_descendant, set_active_descendant, clear_active_descendant),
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
    (row_count, usize, row_count, set_row_count, clear_row_count),
    (column_count, usize, column_count, set_column_count, clear_column_count),
    (row_index, usize, row_index, set_row_index, clear_row_index),
    (column_index, usize, column_index, set_column_index, clear_column_index),
    (row_span, usize, row_span, set_row_span, clear_row_span),
    (column_span, usize, column_span, set_column_span, clear_column_span),
    (level, usize, level, set_level, clear_level),
    (size_of_set, usize, size_of_set, set_size_of_set, clear_size_of_set),
    (position_in_set, usize, position_in_set, set_position_in_set, clear_position_in_set),
    (invalid, Invalid, invalid, set_invalid, clear_invalid),
    (toggled, Toggled, toggled, set_toggled, clear_toggled),
    (live, Live, live, set_live, clear_live),
    (orientation, Orientation, orientation, set_orientation, clear_orientation),
    (sort_direction, SortDirection, sort_direction, set_sort_direction, clear_sort_direction),
    (aria_current, AriaCurrent, aria_current, set_aria_current, clear_aria_current),
    (auto_complete, AutoComplete, auto_complete, set_auto_complete, clear_auto_complete),
    (has_popup, HasPopup, has_popup, set_has_popup, clear_has_popup),
    (list_style, ListStyle, list_style, set_list_style, clear_list_style),
    (tree_id, TreeId, tree_id, set_tree_id, clear_tree_id),
}