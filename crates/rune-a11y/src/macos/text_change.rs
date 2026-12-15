//! `AXSelectedTextChanged` 7-key `userInfo` classification across `Role::TextRun` and
//! [`crate::long_text`] fields for VoiceOver.

#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::NSAccessibilityNotificationUserInfoKey;
use objc2_foundation::{NSMutableDictionary, NSNumber, NSString};

use crate::long_text::long_text;
use crate::NodeRef;

use super::node::PlatformNode;

pub(crate) const AX_TEXT_STATE_CHANGE_TYPE_KEY: &str = "AXTextStateChangeType";
pub(crate) const AX_TEXT_SELECTION_DIRECTION_KEY: &str = "AXTextSelectionDirection";
pub(crate) const AX_TEXT_SELECTION_GRANULARITY_KEY: &str = "AXTextSelectionGranularity";
pub(crate) const AX_TEXT_STATE_SYNC_KEY: &str = "AXTextStateSync";
pub(crate) const AX_TEXT_SELECTION_CHANGED_FOCUS_KEY: &str = "AXTextSelectionChangedFocus";
pub(crate) const AX_TEXT_CHANGE_ELEMENT_KEY: &str = "AXTextChangeElement";
pub(crate) const AX_TEXT_EDIT_TYPE_KEY: &str = "AXTextEditType";

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TextStateChangeType {
    Unknown = 0,
    Edit = 1,
    SelectionMove = 2,
    SelectionExtend = 3,
    SelectionBoundary = 4,
}

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TextSelectionDirection {
    Unknown = 0,
    Beginning = 1,
    End = 2,
    Previous = 3,
    Next = 4,
    Discontiguous = 5,
}

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TextSelectionGranularity {
    Unknown = 0,
    Character = 1,
    Word = 2,
    Line = 3,
    Sentence = 4,
    Paragraph = 5,
    Page = 6,
    Document = 7,
}

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TextEditType {
    Unknown = 0,
    Delete = 1,
    Insert = 2,
    Typing = 3,
    Dictation = 4,
    Cut = 5,
    Paste = 6,
    AttributesChange = 7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextSelectionChange {
    pub(crate) change_type: TextStateChangeType,
    pub(crate) direction: TextSelectionDirection,
    pub(crate) granularity: TextSelectionGranularity,
    pub(crate) edit_type: Option<TextEditType>,
    pub(crate) state_sync: bool,
    pub(crate) changed_focus: bool,
}

fn set_user_info_object(
    user_info: &NSMutableDictionary<NSAccessibilityNotificationUserInfoKey, AnyObject>,
    key: &str,
    value: &AnyObject,
) {
    let key = NSString::from_str(key);
    // SAFETY: `key` is a valid `NSString` conforming to `NSCopying` and `value` is a live object.
    unsafe {
        user_info.setObject_forKey(value, ProtocolObject::from_ref(&*key));
    }
}

pub(crate) fn build_text_selection_user_info(
    platform_node: &PlatformNode,
    change: TextSelectionChange,
) -> Retained<NSMutableDictionary<NSAccessibilityNotificationUserInfoKey, AnyObject>> {
    let user_info = NSMutableDictionary::<NSAccessibilityNotificationUserInfoKey, AnyObject>::new();

    let change_type = NSNumber::new_usize(change.change_type as usize);
    set_user_info_object(&user_info, AX_TEXT_STATE_CHANGE_TYPE_KEY, &change_type);

    let direction = NSNumber::new_usize(change.direction as usize);
    set_user_info_object(&user_info, AX_TEXT_SELECTION_DIRECTION_KEY, &direction);

    let granularity = NSNumber::new_usize(change.granularity as usize);
    set_user_info_object(&user_info, AX_TEXT_SELECTION_GRANULARITY_KEY, &granularity);

    let state_sync = NSNumber::new_bool(change.state_sync);
    set_user_info_object(&user_info, AX_TEXT_STATE_SYNC_KEY, &state_sync);

    let changed_focus = NSNumber::new_bool(change.changed_focus);
    set_user_info_object(
        &user_info,
        AX_TEXT_SELECTION_CHANGED_FOCUS_KEY,
        &changed_focus,
    );

    set_user_info_object(&user_info, AX_TEXT_CHANGE_ELEMENT_KEY, platform_node);

    if let Some(edit_type) = change.edit_type {
        let edit_type = NSNumber::new_usize(edit_type as usize);
        set_user_info_object(&user_info, AX_TEXT_EDIT_TYPE_KEY, &edit_type);
    }

    user_info
}

mod granularity;

use granularity::{
    classify_edit, classify_long_edit, compare_text_runs, has_valid_text_run_selection,
    is_character_step_long, is_character_step_text_runs, range_granularity_long_text,
    range_granularity_text_runs, selection_direction, step_granularity_long_text,
    step_granularity_text_runs,
};

pub(crate) fn derive_text_selection_change(
    old_node: &NodeRef<'_>,
    new_node: &NodeRef<'_>,
    text_changed_hint: bool,
) -> TextSelectionChange {
    let changed_focus = !old_node.is_focused() && new_node.is_focused();
    let is_editable = new_node.is_text_input() && !new_node.is_read_only();
    let state_sync = changed_focus || !is_editable || !new_node.is_focused();

    if old_node.supports_text_ranges() && new_node.supports_text_ranges() {
        let (runs_differ, old_usv_len, new_usv_len) = compare_text_runs(old_node, new_node);
        let text_changed =
            text_changed_hint || runs_differ || old_node.raw_value() != new_node.raw_value();

        let old_pos = has_valid_text_run_selection(old_node).then(|| {
            (
                old_node.text_selection_anchor().unwrap(),
                old_node.text_selection_focus().unwrap(),
            )
        });
        let new_pos = has_valid_text_run_selection(new_node).then(|| {
            (
                new_node.text_selection_anchor().unwrap(),
                new_node.text_selection_focus().unwrap(),
            )
        });

        if text_changed {
            let old_usv = old_pos
                .as_ref()
                .map(|(a, f)| (a.to_global_usv_index(), f.to_global_usv_index()));
            let new_usv = new_pos
                .as_ref()
                .map(|(a, f)| (a.to_global_usv_index(), f.to_global_usv_index()));
            return classify_edit(
                old_usv_len,
                new_usv_len,
                old_usv,
                new_usv,
                state_sync,
                changed_focus,
            );
        }

        let doc_u16 = new_node.document_end().to_global_utf16_index();
        let Some((new_anchor, new_focus)) = new_pos else {
            return TextSelectionChange {
                change_type: TextStateChangeType::SelectionMove,
                direction: TextSelectionDirection::Unknown,
                granularity: TextSelectionGranularity::Unknown,
                edit_type: None,
                state_sync: true,
                changed_focus,
            };
        };
        let na_u16 = new_anchor.to_global_utf16_index();
        let nf_u16 = new_focus.to_global_utf16_index();
        let new_is_caret = na_u16 == nf_u16;

        let Some((old_anchor, old_focus)) = old_pos else {
            let (change_type, direction, granularity) = if new_is_caret {
                (
                    TextStateChangeType::SelectionMove,
                    TextSelectionDirection::Unknown,
                    TextSelectionGranularity::Unknown,
                )
            } else {
                let direction = if nf_u16 > na_u16 {
                    TextSelectionDirection::Next
                } else {
                    TextSelectionDirection::Previous
                };
                let granularity =
                    range_granularity_text_runs(new_node, &new_anchor, &new_focus, doc_u16);
                (TextStateChangeType::SelectionExtend, direction, granularity)
            };
            return TextSelectionChange {
                change_type,
                direction,
                granularity,
                edit_type: None,
                state_sync,
                changed_focus,
            };
        };

        let oa_u16 = old_anchor.to_global_utf16_index();
        let of_u16 = old_focus.to_global_utf16_index();
        let old_is_caret = oa_u16 == of_u16;
        let old_start = oa_u16.min(of_u16);
        let old_end = oa_u16.max(of_u16);

        let change_type = if new_is_caret {
            TextStateChangeType::SelectionMove
        } else {
            TextStateChangeType::SelectionExtend
        };
        let direction = selection_direction(oa_u16, of_u16, na_u16, nf_u16, doc_u16);

        let granularity = if !new_is_caret && oa_u16 != na_u16 {
            range_granularity_text_runs(new_node, &new_anchor, &new_focus, doc_u16)
        } else if !old_is_caret && new_is_caret && (nf_u16 == old_start || nf_u16 == old_end) {
            if oa_u16 == na_u16
                && of_u16 != nf_u16
                && new_node
                    .text_position_from_global_utf16_index(of_u16)
                    .is_some_and(|from| is_character_step_text_runs(&from, of_u16, nf_u16))
            {
                TextSelectionGranularity::Character
            } else {
                TextSelectionGranularity::Unknown
            }
        } else if of_u16 != nf_u16 {
            if let Some(from) = new_node.text_position_from_global_utf16_index(of_u16) {
                step_granularity_text_runs(new_node, &from, of_u16, &new_focus, nf_u16, doc_u16)
            } else {
                TextSelectionGranularity::Unknown
            }
        } else {
            TextSelectionGranularity::Unknown
        };

        return TextSelectionChange {
            change_type,
            direction,
            granularity,
            edit_type: None,
            state_sync,
            changed_focus,
        };
    }

    if let (Some((old_text, old_sel)), Some((new_text, new_sel))) =
        (long_text(old_node), long_text(new_node))
    {
        let oa = old_text.clamp(old_sel.anchor.character_index);
        let of = old_text.clamp(old_sel.focus.character_index);
        let na = new_text.clamp(new_sel.anchor.character_index);
        let nf = new_text.clamp(new_sel.focus.character_index);

        if text_changed_hint || old_text.0 != new_text.0 {
            return classify_long_edit(old_text, new_text, oa, of, nf, state_sync, changed_focus);
        }

        let old_is_caret = oa == of;
        let new_is_caret = na == nf;
        let old_start = oa.min(of);
        let old_end = oa.max(of);

        let change_type = if new_is_caret {
            TextStateChangeType::SelectionMove
        } else {
            TextStateChangeType::SelectionExtend
        };
        let direction = selection_direction(oa, of, na, nf, new_text.len());

        let granularity = if !new_is_caret && oa != na {
            range_granularity_long_text(new_node, new_text, na, nf)
        } else if !old_is_caret && new_is_caret && (nf == old_start || nf == old_end) {
            if oa == na && of != nf && is_character_step_long(new_text, of, nf) {
                TextSelectionGranularity::Character
            } else {
                TextSelectionGranularity::Unknown
            }
        } else if of != nf {
            step_granularity_long_text(new_node, new_text, of, nf)
        } else {
            TextSelectionGranularity::Unknown
        };

        return TextSelectionChange {
            change_type,
            direction,
            granularity,
            edit_type: None,
            state_sync,
            changed_focus,
        };
    }

    let (old_len, old_sel) = if let Some((t, s)) = long_text(old_node) {
        (
            t.len(),
            Some((
                t.clamp(s.anchor.character_index),
                t.clamp(s.focus.character_index),
            )),
        )
    } else if old_node.supports_text_ranges() {
        let sel = has_valid_text_run_selection(old_node).then(|| {
            (
                old_node.text_selection_anchor().unwrap().to_global_usv_index(),
                old_node.text_selection_focus().unwrap().to_global_usv_index(),
            )
        });
        (old_node.document_end().to_global_usv_index(), sel)
    } else {
        (0, None)
    };
    let (new_len, new_sel) = if let Some((t, s)) = long_text(new_node) {
        (
            t.len(),
            Some((
                t.clamp(s.anchor.character_index),
                t.clamp(s.focus.character_index),
            )),
        )
    } else if new_node.supports_text_ranges() {
        let sel = has_valid_text_run_selection(new_node).then(|| {
            (
                new_node.text_selection_anchor().unwrap().to_global_usv_index(),
                new_node.text_selection_focus().unwrap().to_global_usv_index(),
            )
        });
        (new_node.document_end().to_global_usv_index(), sel)
    } else {
        (0, None)
    };

    classify_edit(old_len, new_len, old_sel, new_sel, state_sync, changed_focus)
}