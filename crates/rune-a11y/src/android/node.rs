//! `NodeWrapper` mapping [`crate::NodeRef`] semantics to Android `AccessibilityNodeInfo`.
//!
//! Supports both standard `Role::TextRun` text fields (`supports_text_ranges()`) and Rune's
//! `>64 KiB` long-text protocol ([`crate::long_text::long_text`]).

#![cfg_attr(all(target_os = "android", feature = "android"), allow(unsafe_code))]
#![cfg_attr(not(all(target_os = "android", feature = "android")), forbid(unsafe_code))]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(all(target_os = "android", feature = "android"))]
use rune_core::android_ffi::{jint, jobject, jvalue};

use super::util::android_filter as filter;
#[cfg(any(all(target_os = "android", feature = "android"), test))]
use crate::filter::{FilterResult, VisibleClip, visible_clip_rect};
#[cfg(any(all(target_os = "android", feature = "android"), test))]
use crate::geometry::Rect;
#[cfg(any(all(target_os = "android", feature = "android"), test))]
use crate::roles::Live;
use crate::roles::{Action, Role, Toggled};
use crate::tree::NodeRef;

#[cfg(all(target_os = "android", feature = "android"))]
use super::jni_ext::{Jni, jbool, range_to_java};
#[cfg(all(target_os = "android", feature = "android"))]
use super::util::{
    ACTION_CLICK, ACTION_FOCUS, ACTION_NEXT_AT_MOVEMENT_GRANULARITY,
    ACTION_PREVIOUS_AT_MOVEMENT_GRANULARITY, ACTION_SCROLL_BACKWARD, ACTION_SCROLL_FORWARD,
    ACTION_SET_SELECTION, ACTION_SET_TEXT, MOVEMENT_GRANULARITY_CHARACTER,
    MOVEMENT_GRANULARITY_LINE,
    MOVEMENT_GRANULARITY_PARAGRAPH, MOVEMENT_GRANULARITY_WORD,
};
#[cfg(any(all(target_os = "android", feature = "android"), test))]
use super::util::{
    LIVE_REGION_ASSERTIVE, LIVE_REGION_NONE, LIVE_REGION_POLITE, NodeIdMap, android_filter_local,
    android_filter_under_exposed_parent, android_filtered_parent,
};
use super::util::Range;

#[cfg(all(target_os = "android", feature = "android"))]
pub(crate) fn add_action(jni: Jni<'_>, node_info: jobject, action: jint) -> bool {
    // Uses `addAction(int)` for bitmask actions so JNI avoids allocating `AccessibilityAction`
    // objects per call; non-bitmask actions (like `ACTION_SET_PROGRESS`) use the object overload.
    jni.call_void(node_info, c"addAction", c"(I)V", &[jvalue { i: action }])
}

pub(crate) struct NodeWrapper<'a>(pub(crate) &'a NodeRef<'a>);

#[cfg(any(all(target_os = "android", feature = "android"), test))]
pub(crate) const BOOL_PROP_METHODS: [&core::ffi::CStr; 9] = [
    c"setClickable",
    c"setEditable",
    c"setEnabled",
    c"setFocusable",
    c"setFocused",
    c"setPassword",
    c"setScrollable",
    c"setSelected",
    c"setVisibleToUser",
];

impl NodeWrapper<'_> {
    #[cfg_attr(not(any(all(target_os = "android", feature = "android"), test)), allow(dead_code))]
    pub(crate) fn is_clickable(&self) -> bool {
        let can_focus = self.is_focusable() && !self.0.is_focused();
        self.0.is_clickable(&filter) || (can_focus && !self.is_range_control())
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn is_editable(&self) -> bool {
        self.0.is_text_input() && !self.0.is_read_only()
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn is_enabled(&self) -> bool {
        !self.0.is_disabled()
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn is_focusable(&self) -> bool {
        self.0.is_focusable(&filter) && self.0.role() != Role::ScrollView
    }

    pub(crate) fn is_focused(&self) -> bool {
        self.0.is_focused()
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn is_password(&self) -> bool {
        self.0.is_password_input()
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn is_checkable(&self) -> bool {
        self.0.toggled().is_some()
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn is_checked(&self) -> bool {
        matches!(self.0.toggled(), Some(Toggled::True | Toggled::Mixed))
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn is_scrollable(&self) -> bool {
        self.0.supports_action(Action::ScrollDown, &filter)
            || self.0.supports_action(Action::ScrollLeft, &filter)
            || self.0.supports_action(Action::ScrollRight, &filter)
            || self.0.supports_action(Action::ScrollUp, &filter)
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn is_selected(&self) -> bool {
        self.0.is_selected().unwrap_or(false)
    }

    pub(crate) fn range(&self) -> Option<Range> {
        Range::from_node(self.0)
    }

    pub(crate) fn supports_set_text(&self) -> bool {
        self.is_editable()
            && self.is_enabled()
            && self.0.supports_action(Action::SetValue, &filter)
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn supports_set_progress(&self) -> bool {
        self.range().is_some() && self.0.supports_action(Action::SetValue, &filter)
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn is_range_control(&self) -> bool {
        self.0.supports_increment(&filter) || self.0.supports_decrement(&filter)
    }

    pub(crate) fn content_description(&self) -> Option<String> {
        if self.0.label_comes_from_value() {
            self.0.value()
        } else {
            self.0.label()
        }
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn url(&self) -> Option<&str> {
        if self.0.supports_url() || self.0.role() == Role::Image {
            self.0.url()
        } else {
            None
        }
    }

    pub(crate) fn supports_text_navigation(&self) -> bool {
        self.0.supports_action(Action::SetTextSelection, &filter)
            && (self.0.supports_text_ranges() || crate::long_text::long_text(self.0).is_some())
    }

    #[cfg(any(all(target_os = "android", feature = "android"), test))]
    fn visible_bounds(&self, raw_rect: Option<Rect>) -> (Option<Rect>, bool) {
        let clip = visible_clip_rect(self.0);
        let visible = !matches!(clip, VisibleClip::Hidden);
        let clipped = raw_rect.and(match clip {
            VisibleClip::Rect(rect) => Some(rect),
            VisibleClip::Hidden | VisibleClip::Unbounded => None,
        });
        (clipped, visible)
    }

    #[cfg(test)]
    pub(crate) fn bounds_in_parent(&self) -> Option<[i32; 4]> {
        let (rect, _) = self.visible_bounds(self.0.bounding_box());
        let rect = rect?;
        let parent_rect =
            android_filtered_parent(self.0).and_then(|parent| parent.bounding_box());
        Some(bounds_relative_to(rect, parent_rect))
    }

    pub(crate) fn text(&self) -> Option<String> {
        if !self.0.label_comes_from_value() && self.0.raw_value().is_some() {
            return self.0.value();
        }
        self.0
            .supports_text_ranges()
            .then(|| self.0.document_range().text())
    }

    pub(crate) fn text_selection(&self) -> Option<(usize, usize)> {
        if !self.is_focused() {
            return None;
        }
        if self.0.supports_text_ranges() {
            return self.0.text_selection().map(|range| {
                (
                    range.start().to_global_utf16_index(),
                    range.end().to_global_utf16_index(),
                )
            });
        }
        let (lt, sel) = crate::long_text::long_text(self.0)?;
        let drawn = crate::long_text::drawn_state(self.0, lt);
        let (start, len) = lt.utf16_span_with(
            sel.anchor.character_index,
            sel.focus.character_index,
            drawn.content_key,
        );
        Some((start, start + len))
    }

    #[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
    pub(crate) fn class_name(&self) -> &'static str {
        match self.0.role() {
            Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PasswordInput
            | Role::PhoneNumberInput
            | Role::UrlInput => "android.widget.EditText",
            Role::Slider => "android.widget.SeekBar",
            Role::ColorWell
            | Role::ComboBox
            | Role::EditableComboBox
            | Role::DateInput
            | Role::DateTimeInput
            | Role::WeekInput
            | Role::MonthInput
            | Role::TimeInput => "android.widget.Spinner",
            Role::Button => {
                if self.0.supports_toggle() {
                    "android.widget.ToggleButton"
                } else {
                    "android.widget.Button"
                }
            }
            Role::CheckBox => "android.widget.CheckBox",
            Role::RadioButton => "android.widget.RadioButton",
            Role::RadioGroup => "android.widget.RadioGroup",
            Role::Switch => "android.widget.ToggleButton",
            Role::Canvas | Role::Image | Role::SvgRoot => "android.widget.ImageView",
            Role::Meter | Role::ProgressIndicator => "android.widget.ProgressBar",
            Role::TabList => "android.widget.TabWidget",
            Role::Grid | Role::Table | Role::TreeGrid => "android.widget.GridView",
            Role::DescriptionList | Role::List | Role::ListBox | Role::ScrollView => {
                "android.widget.ListView"
            }
            Role::Dialog => "android.app.Dialog",
            Role::RootWebArea => "android.webkit.WebView",
            Role::MenuItem | Role::MenuItemCheckBox | Role::MenuItemRadio => {
                "android.view.MenuItem"
            }
            Role::Label => "android.widget.TextView",
            _ => "android.view.View",
        }
    }

    pub(crate) fn scroll_x(&self) -> Option<i32> {
        self.0
            .scroll_x()
            .map(|value| (value - self.0.scroll_x_min().unwrap_or(0.0)) as i32)
    }

    pub(crate) fn max_scroll_x(&self) -> Option<i32> {
        self.0
            .scroll_x_max()
            .map(|value| (value - self.0.scroll_x_min().unwrap_or(0.0)) as i32)
    }

    pub(crate) fn scroll_y(&self) -> Option<i32> {
        self.0
            .scroll_y()
            .map(|value| (value - self.0.scroll_y_min().unwrap_or(0.0)) as i32)
    }

    pub(crate) fn max_scroll_y(&self) -> Option<i32> {
        self.0
            .scroll_y_max()
            .map(|value| (value - self.0.scroll_y_min().unwrap_or(0.0)) as i32)
    }

    /// Captures all `AccessibilityNodeInfo` properties for `self.0` (which must be the tree root
    /// or satisfy `is_android_exposed(self.0)`).
    #[cfg(any(all(target_os = "android", feature = "android"), test))]
    pub(crate) fn snapshot_node_info(&self, id_map: &mut NodeIdMap) -> NodeInfoSnapshot {
        let rect = self.0.bounding_box();
        let (clipped_rect, visible_to_user) = self.visible_bounds(rect);
        let child_ids = if self.0.data().is_hidden() {
            Vec::new()
        } else {
            let clip_bbox = (android_filter_local(self.0) == FilterResult::Include
                && self.0.clips_children())
            .then_some(rect)
            .flatten();
            self.0
                .filtered_children(move |child| {
                    android_filter_under_exposed_parent(child, clip_bbox)
                })
                .map(|child| id_map.get_or_create_java_id(&child))
                .collect()
        };
        let filtered_parent = android_filtered_parent(self.0);
        let parent = filtered_parent.map(|p| {
            if p.is_root() {
                None
            } else {
                Some(id_map.get_or_create_java_id(&p))
            }
        });
        let bounds = clipped_rect.map(|rect| {
            let parent_rect = filtered_parent.and_then(|p| p.bounding_box());
            (rect, Some(bounds_relative_to(rect, parent_rect)))
        });
        let can_focus = self.is_focusable() && !self.0.is_focused();
        let clickable = self.is_clickable();
        let live_region = match self.0.live() {
            Live::Off => LIVE_REGION_NONE,
            Live::Polite => LIVE_REGION_POLITE,
            Live::Assertive => LIVE_REGION_ASSERTIVE,
        };
        NodeInfoSnapshot {
            child_ids,
            parent,
            bounds,
            checkable: self.is_checkable(),
            checked: self.is_checked(),
            bool_props: [
                clickable,
                self.is_editable(),
                self.is_enabled(),
                self.is_focusable(),
                self.is_focused(),
                self.is_password(),
                self.is_scrollable(),
                self.is_selected(),
                visible_to_user,
            ],
            content_description: self.content_description(),
            text: self.text(),
            text_selection: self.text_selection(),
            url: self.url().map(str::to_owned),
            class_name: self.class_name(),
            add_click: clickable,
            add_focus: can_focus,
            supports_set_text: self.supports_set_text(),
            supports_text_navigation: self.supports_text_navigation(),
            scroll_backward: self.0.supports_action(Action::ScrollLeft, &filter)
                || self.0.supports_action(Action::ScrollUp, &filter)
                || self.0.supports_decrement(&filter),
            scroll_forward: self.0.supports_action(Action::ScrollRight, &filter)
                || self.0.supports_action(Action::ScrollDown, &filter)
                || self.0.supports_increment(&filter),
            range: self.range(),
            supports_set_progress: self.supports_set_progress(),
            live_region,
        }
    }
}

#[cfg(any(all(target_os = "android", feature = "android"), test))]
#[inline]
fn bounds_relative_to(rect: Rect, parent_rect: Option<Rect>) -> [i32; 4] {
    let (ox, oy) = parent_rect.map_or((0.0, 0.0), |parent_rect| (parent_rect.x0, parent_rect.y0));
    [
        (rect.x0 - ox) as i32,
        (rect.y0 - oy) as i32,
        (rect.x1 - ox) as i32,
        (rect.y1 - oy) as i32,
    ]
}

/// Owned snapshot of all `AccessibilityNodeInfo` properties extracted under the tree read lock
/// so JNI calls in `Adapter::create_accessibility_node_info` run completely lock-free.
#[cfg(any(all(target_os = "android", feature = "android"), test))]
#[cfg_attr(not(all(target_os = "android", feature = "android")), allow(dead_code))]
pub(crate) struct NodeInfoSnapshot {
    child_ids: Vec<i32>,
    parent: Option<Option<i32>>,
    pub(crate) bounds: Option<(crate::geometry::Rect, Option<[i32; 4]>)>,
    checkable: bool,
    checked: bool,
    pub(crate) bool_props: [bool; 9],
    content_description: Option<String>,
    text: Option<String>,
    text_selection: Option<(usize, usize)>,
    url: Option<String>,
    class_name: &'static str,
    pub(crate) add_click: bool,
    add_focus: bool,
    pub(crate) supports_set_text: bool,
    supports_text_navigation: bool,
    scroll_backward: bool,
    scroll_forward: bool,
    range: Option<Range>,
    supports_set_progress: bool,
    live_region: i32,
}

#[cfg(all(target_os = "android", feature = "android"))]
impl NodeInfoSnapshot {
    pub(crate) fn populate_jni(
        &self,
        jni: Jni<'_>,
        host: jobject,
        node_info: jobject,
    ) -> bool {
        for &child_id in &self.child_ids {
            if !jni.call_void(
                node_info,
                c"addChild",
                c"(Landroid/view/View;I)V",
                &[jvalue { l: host }, jvalue { i: child_id }],
            ) {
                return false;
            }
        }
        if let Some(parent) = self.parent {
            let ok = match parent {
                None => jni.call_void(
                    node_info,
                    c"setParent",
                    c"(Landroid/view/View;)V",
                    &[jvalue { l: host }],
                ),
                Some(parent_id) => jni.call_void(
                    node_info,
                    c"setParent",
                    c"(Landroid/view/View;I)V",
                    &[jvalue { l: host }, jvalue { i: parent_id }],
                ),
            };
            if !ok {
                return false;
            }
        }

        if let Some((rect, bounds_in_parent)) = self.bounds {
            let Some(location) = jni.new_int_array(2) else {
                return false;
            };
            if !jni.call_void(
                host,
                c"getLocationOnScreen",
                c"([I)V",
                &[jvalue { l: location.raw() }],
            ) {
                return false;
            }
            let mut location_buf = [0i32; 2];
            if !jni.get_int_array_region(location.raw(), &mut location_buf) {
                return false;
            }
            let host_x = location_buf[0];
            let host_y = location_buf[1];
            let Some(rect_cls) = jni.find_class(c"android/graphics/Rect") else {
                return false;
            };
            if let Some([pl, pt, pr, pb]) = bounds_in_parent {
                let Some(parent_rect) = jni.new_object(
                    rect_cls.raw(),
                    c"(IIII)V",
                    &[
                        jvalue { i: pl },
                        jvalue { i: pt },
                        jvalue { i: pr },
                        jvalue { i: pb },
                    ],
                ) else {
                    return false;
                };
                if !jni.call_void(
                    node_info,
                    c"setBoundsInParent",
                    c"(Landroid/graphics/Rect;)V",
                    &[jvalue { l: parent_rect.raw() }],
                ) {
                    return false;
                }
            }
            let Some(android_rect) = jni.new_object(
                rect_cls.raw(),
                c"(IIII)V",
                &[
                    jvalue { i: (rect.x0 as jint).saturating_add(host_x) },
                    jvalue { i: (rect.y0 as jint).saturating_add(host_y) },
                    jvalue { i: (rect.x1 as jint).saturating_add(host_x) },
                    jvalue { i: (rect.y1 as jint).saturating_add(host_y) },
                ],
            ) else {
                return false;
            };
            if !jni.call_void(
                node_info,
                c"setBoundsInScreen",
                c"(Landroid/graphics/Rect;)V",
                &[jvalue { l: android_rect.raw() }],
            ) {
                return false;
            }
        }

        if self.checkable {
            if !jni.call_void(
                node_info,
                c"setCheckable",
                c"(Z)V",
                &[jvalue { z: jbool(true) }],
            ) || !jni.call_void(
                node_info,
                c"setChecked",
                c"(Z)V",
                &[jvalue { z: jbool(self.checked) }],
            ) {
                return false;
            }
        }
        for (method, value) in BOOL_PROP_METHODS.into_iter().zip(self.bool_props) {
            if !jni.call_void(node_info, method, c"(Z)V", &[jvalue { z: jbool(value) }]) {
                return false;
            }
        }

        if let Some(desc) = &self.content_description {
            let Some(jdesc) = jni.new_utf16_string(desc) else {
                return false;
            };
            if !jni.call_void(
                node_info,
                c"setContentDescription",
                c"(Ljava/lang/CharSequence;)V",
                &[jvalue { l: jdesc.raw() }],
            ) {
                return false;
            }
        }
        if let Some(text) = &self.text {
            let Some(jtext) = jni.new_utf16_string(text) else {
                return false;
            };
            if !jni.call_void(
                node_info,
                c"setText",
                c"(Ljava/lang/CharSequence;)V",
                &[jvalue { l: jtext.raw() }],
            ) {
                return false;
            }
        }
        if let Some((start, end)) = self.text_selection {
            let s = start.min(i32::MAX as usize) as jint;
            let e = end.min(i32::MAX as usize) as jint;
            if !jni.call_void(
                node_info,
                c"setTextSelection",
                c"(II)V",
                &[jvalue { i: s }, jvalue { i: e }],
            ) {
                return false;
            }
        }

        if let Some(url) = &self.url {
            let Some(extras) = jni.call_obj(node_info, c"getExtras", c"()Landroid/os/Bundle;", &[])
            else {
                return false;
            };
            if !extras.is_null() {
                let Some(key) = jni.new_utf16_string("AccessibilityNodeInfo.targetUrl") else {
                    return false;
                };
                let Some(val) = jni.new_utf16_string(url) else {
                    return false;
                };
                if !jni.call_void(
                    extras.raw(),
                    c"putString",
                    c"(Ljava/lang/String;Ljava/lang/String;)V",
                    &[jvalue { l: key.raw() }, jvalue { l: val.raw() }],
                ) {
                    return false;
                }
            }
        }

        let Some(cls_name) = jni.new_utf16_string(self.class_name) else {
            return false;
        };
        if !jni.call_void(
            node_info,
            c"setClassName",
            c"(Ljava/lang/CharSequence;)V",
            &[jvalue { l: cls_name.raw() }],
        ) {
            return false;
        }

        if self.add_click && !add_action(jni, node_info, ACTION_CLICK) {
            return false;
        }
        if self.add_focus && !add_action(jni, node_info, ACTION_FOCUS) {
            return false;
        }
        if self.supports_set_text && !add_action(jni, node_info, ACTION_SET_TEXT) {
            return false;
        }
        if self.supports_text_navigation {
            if !add_action(jni, node_info, ACTION_SET_SELECTION)
                || !add_action(jni, node_info, ACTION_NEXT_AT_MOVEMENT_GRANULARITY)
                || !add_action(jni, node_info, ACTION_PREVIOUS_AT_MOVEMENT_GRANULARITY)
            {
                return false;
            }
            let granularities = MOVEMENT_GRANULARITY_CHARACTER
                | MOVEMENT_GRANULARITY_WORD
                | MOVEMENT_GRANULARITY_LINE
                | MOVEMENT_GRANULARITY_PARAGRAPH;
            if !jni.call_void(
                node_info,
                c"setMovementGranularities",
                c"(I)V",
                &[jvalue { i: granularities }],
            ) {
                return false;
            }
        }
        if self.scroll_backward && !add_action(jni, node_info, ACTION_SCROLL_BACKWARD) {
            return false;
        }
        if self.scroll_forward && !add_action(jni, node_info, ACTION_SCROLL_FORWARD) {
            return false;
        }

        if let Some(range) = self.range {
            let Some(range_info) = range_to_java(jni, range) else {
                return false;
            };
            if !jni.call_void(
                node_info,
                c"setRangeInfo",
                c"(Landroid/view/accessibility/AccessibilityNodeInfo$RangeInfo;)V",
                &[jvalue { l: range_info.raw() }],
            ) {
                return false;
            }
        }
        if self.supports_set_progress {
            let Some(action_cls) =
                jni.find_class(c"android/view/accessibility/AccessibilityNodeInfo$AccessibilityAction")
            else {
                return false;
            };
            let Some(action_obj) = jni.get_static_obj_field(
                action_cls.raw(),
                c"ACTION_SET_PROGRESS",
                c"Landroid/view/accessibility/AccessibilityNodeInfo$AccessibilityAction;",
            ) else {
                return false;
            };
            if !action_obj.is_null()
                && !jni.call_void(
                    node_info,
                    c"addAction",
                    c"(Landroid/view/accessibility/AccessibilityNodeInfo$AccessibilityAction;)V",
                    &[jvalue { l: action_obj.raw() }],
                )
            {
                return false;
            }
        }

        jni.call_void(
            node_info,
            c"setLiveRegion",
            c"(I)V",
            &[jvalue { i: self.live_region }],
        )
    }
}