//! [`NodeWrapper`] mapping `rune_a11y::NodeRef` properties, roles, headings, landmarks, and
//! simple property-change diffs onto UI Automation property IDs and variants.

#![allow(non_upper_case_globals)]

use std::fmt::Write;
use std::sync::Arc;

use rune_core::com::{ComPtr, IUnknown, Variant as ComVariant};
use rune_win32::Win32::UI::Accessibility::*;

use crate::long_text::long_text;
use crate::{
    Action, AriaCurrent, FilterResult, HasPopup, Live, NodeId, NodeRef, Orientation, Role,
    SortDirection, Toggled, common_filter as filter,
};

use super::com::IRawElementProviderSimple;
use super::context::Context;
use super::document::{VisibleClip, visible_clip_rect};
use super::node::PlatformNodeHandle;
use super::util::{AriaProperties, LocaleName, QueuedEvent, StrWrapper, Variant, WideString};

pub(crate) struct NodeWrapper<'a> {
    pub(crate) node: &'a NodeRef<'a>,
    pub(crate) string_buffer: &'a mut Vec<u16>,
}

impl NodeWrapper<'_> {
    pub(crate) fn control_type(&self) -> UIA_CONTROLTYPE_ID {
        match self.node.role() {
            Role::Unknown | Role::TextRun => UIA_CustomControlTypeId,
            Role::Cell | Role::GridCell | Role::Row => UIA_DataItemControlTypeId,
            Role::RowHeader | Role::ColumnHeader => UIA_HeaderItemControlTypeId,
            Role::Label | Role::Alert | Role::Code | Role::Heading | Role::ListMarker => {
                UIA_TextControlTypeId
            }
            Role::Image | Role::Canvas | Role::SvgRoot => UIA_ImageControlTypeId,
            Role::Link => UIA_HyperlinkControlTypeId,
            Role::ListItem | Role::ListBoxOption | Role::MenuListOption | Role::Term => {
                UIA_ListItemControlTypeId
            }
            Role::TreeItem => UIA_TreeItemControlTypeId,
            Role::MenuItem => UIA_MenuItemControlTypeId,
            Role::CheckBox | Role::MenuItemCheckBox => UIA_CheckBoxControlTypeId,
            Role::RadioButton | Role::MenuItemRadio => UIA_RadioButtonControlTypeId,
            Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::DateInput
            | Role::DateTimeInput
            | Role::WeekInput
            | Role::MonthInput
            | Role::TimeInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PasswordInput
            | Role::PhoneNumberInput
            | Role::UrlInput => UIA_EditControlTypeId,
            Role::Button | Role::DefaultButton | Role::Switch | Role::ColorWell => {
                UIA_ButtonControlTypeId
            }
            Role::Pane | Role::Application | Role::ScrollView | Role::TabPanel | Role::Timer => UIA_PaneControlTypeId,
            Role::List | Role::DescriptionList | Role::ListBox => UIA_ListControlTypeId,
            Role::Table => UIA_TableControlTypeId,
            Role::Menu => UIA_MenuControlTypeId,
            Role::AlertDialog | Role::Dialog | Role::Window => UIA_WindowControlTypeId,
            Role::ComboBox | Role::EditableComboBox => UIA_ComboBoxControlTypeId,
            Role::Document | Role::Terminal | Role::RootWebArea => UIA_DocumentControlTypeId,
            Role::Grid | Role::TreeGrid => UIA_DataGridControlTypeId,
            Role::MenuBar => UIA_MenuBarControlTypeId,
            Role::Meter | Role::ProgressIndicator => UIA_ProgressBarControlTypeId,
            Role::ScrollBar => UIA_ScrollBarControlTypeId,
            Role::Slider => UIA_SliderControlTypeId,
            Role::SpinButton => UIA_SpinnerControlTypeId,
            Role::Splitter => {
                if self.is_focusable() {
                    UIA_ThumbControlTypeId
                } else {
                    UIA_SeparatorControlTypeId
                }
            }
            Role::Status => UIA_StatusBarControlTypeId,
            Role::Tab => UIA_TabItemControlTypeId,
            Role::TabList => UIA_TabControlTypeId,
            Role::Toolbar => UIA_ToolBarControlTypeId,
            Role::Tooltip => UIA_ToolTipControlTypeId,
            Role::Tree => UIA_TreeControlTypeId,
            _ => UIA_GroupControlTypeId,
        }
    }

    pub(crate) fn localized_control_type(&mut self) -> Option<StrWrapper<'_>> {
        let desc = self.node.role_description().or_else(|| (self.node.role() == Role::Mark).then_some("highlight"));
        desc.map(|s| StrWrapper::new(s, self.string_buffer))
    }

    pub(crate) fn aria_role(&mut self) -> Option<StrWrapper<'_>> {
        match self.node.role() {
            Role::Alert => Some("alert"),
            Role::AlertDialog => Some("alertdialog"),
            Role::Application => Some("application"),
            Role::Article => Some("article"),
            Role::Banner | Role::Header => Some("banner"),
            Role::Button | Role::DefaultButton => Some("button"),
            Role::Blockquote => Some("blockquote"),
            Role::Cell => Some("cell"),
            Role::CheckBox => Some("checkbox"),
            Role::Code => Some("code"),
            Role::ColumnHeader => Some("columnheader"),
            Role::ComboBox | Role::EditableComboBox => Some("combobox"),
            Role::Comment => Some("comment"),
            Role::Complementary => Some("complementary"),
            Role::ContentInfo | Role::Footer => Some("contentinfo"),
            Role::Definition => Some("definition"),
            Role::Dialog => Some("dialog"),
            Role::Document | Role::RootWebArea | Role::Terminal => Some("document"),
            Role::Feed => Some("feed"),
            Role::Figure => Some("figure"),
            Role::Form => Some("form"),
            Role::GenericContainer => Some("generic"),
            Role::Grid => Some("grid"),
            Role::GridCell => Some("gridcell"),
            Role::Group | Role::Details => Some("group"),
            Role::Heading => Some("heading"),
            Role::Image | Role::Canvas => Some("img"),
            Role::Link => Some("link"),
            Role::List | Role::DescriptionList => Some("list"),
            Role::ListBox => Some("listbox"),
            Role::ListItem => Some("listitem"),
            Role::Log => Some("log"),
            Role::Main => Some("main"),
            Role::Mark => Some("mark"),
            Role::Menu => Some("menu"),
            Role::MenuBar => Some("menubar"),
            Role::MenuItem => Some("menuitem"),
            Role::MenuItemCheckBox => Some("menuitemcheckbox"),
            Role::MenuItemRadio => Some("menuitemradio"),
            Role::Meter => Some("meter"),
            Role::Navigation => Some("navigation"),
            Role::Note => Some("note"),
            Role::ListBoxOption | Role::MenuListOption => Some("option"),
            Role::Paragraph => Some("paragraph"),
            Role::ProgressIndicator => Some("progressbar"),
            Role::RadioButton => Some("radio"),
            Role::RadioGroup => Some("radiogroup"),
            Role::Region | Role::Pane | Role::Window | Role::Unknown | Role::ScrollView => {
                Some("region")
            }
            Role::Row => Some("row"),
            Role::RowGroup => Some("rowgroup"),
            Role::RowHeader => Some("rowheader"),
            Role::ScrollBar => Some("scrollbar"),
            Role::Search => Some("search"),
            Role::SearchInput => Some("searchbox"),
            Role::SectionFooter => Some("sectionfooter"),
            Role::SectionHeader => Some("sectionheader"),
            Role::Splitter => Some("separator"),
            Role::Slider => Some("slider"),
            Role::SpinButton => Some("spinbutton"),
            Role::Status => Some("status"),
            Role::Switch => Some("switch"),
            Role::Tab => Some("tab"),
            Role::Table => Some("table"),
            Role::TabList => Some("tablist"),
            Role::TabPanel => Some("tabpanel"),
            Role::Term => Some("term"),
            Role::TextInput
            | Role::MultilineTextInput
            | Role::DateInput
            | Role::DateTimeInput
            | Role::WeekInput
            | Role::MonthInput
            | Role::TimeInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PasswordInput
            | Role::PhoneNumberInput
            | Role::UrlInput
            | Role::ColorWell => Some("textbox"),
            Role::Timer => Some("timer"),
            Role::Toolbar => Some("toolbar"),
            Role::Tooltip => Some("tooltip"),
            Role::Tree => Some("tree"),
            Role::TreeGrid => Some("treegrid"),
            Role::TreeItem => Some("treeitem"),
            _ => None,
        }
        .map(|s| StrWrapper::new(s, self.string_buffer))
    }

    pub(crate) fn name(&mut self) -> Option<WideString<'_>> {
        let mut result = WideString::new(self.string_buffer);
        let wrote = if self.node.label_comes_from_value() {
            self.node.write_value(&mut result).unwrap()
        } else {
            let mut label = String::new();
            let ok = self.node.write_label(&mut label).unwrap();
            if ok {
                result.write_str(&label).unwrap();
            }
            ok
        };
        wrote.then_some(result)
    }

    /// UIA `Name` property value: strips trailing `U+200B` parity markers appended by Rune's
    /// `Announcement::words()` on live regions while leaving raw [`Self::name`] intact so
    /// `changes.rs` still detects repeated identical announcements and raises notifications.
    fn exposed_name(&mut self) -> Option<WideString<'_>> {
        if self.node.live() == Live::Off {
            return self.name();
        }
        let mut raw = String::new();
        let wrote = if self.node.label_comes_from_value() {
            self.node.write_value(&mut raw).unwrap()
        } else {
            self.node.write_label(&mut raw).unwrap()
        };
        if !wrote {
            return None;
        }
        let trimmed = raw.trim_end_matches('\u{200B}');
        if trimmed.is_empty() && !raw.is_empty() {
            return None;
        }
        let mut result = WideString::new(self.string_buffer);
        result.write_str(trimmed).unwrap();
        Some(result)
    }

    pub(crate) fn description(&mut self) -> Option<WideString<'_>> {
        self.node.description().map(|s| {
            let mut result = WideString::new(self.string_buffer);
            result.write_str(&s).unwrap();
            result
        })
    }

    pub(crate) fn culture(&self) -> Option<LocaleName<'_>> {
        self.node.language().map(LocaleName)
    }

    pub(crate) fn placeholder(&mut self) -> Option<StrWrapper<'_>> {
        self.node
            .placeholder()
            .map(|s| StrWrapper::new(s, self.string_buffer))
    }

    pub(crate) fn is_content_element(&self) -> bool {
        filter(self.node) == FilterResult::Include
    }

    pub(crate) fn aria_properties(&mut self) -> Option<WideString<'_>> {
        let mut result = WideString::new(self.string_buffer);
        let mut properties = AriaProperties::new(&mut result);

        if self.node.is_busy() {
            properties.write_bool_property("busy", true).unwrap();
        }
        if let Some(current) = self.node.aria_current()
            && current != AriaCurrent::False
        {
            properties
                .write_property(
                    "current",
                    match current {
                        AriaCurrent::True => "true",
                        AriaCurrent::Page => "page",
                        AriaCurrent::Step => "step",
                        AriaCurrent::Location => "location",
                        AriaCurrent::Date => "date",
                        AriaCurrent::Time => "time",
                        AriaCurrent::False => unreachable!(),
                    },
                )
                .unwrap();
        }
        if let Some(has_popup) = self.node.has_popup() {
            properties
                .write_property(
                    "haspopup",
                    match has_popup {
                        HasPopup::Menu => "menu",
                        HasPopup::Listbox => "listbox",
                        HasPopup::Tree => "tree",
                        HasPopup::Grid => "grid",
                        HasPopup::Dialog => "dialog",
                    },
                )
                .unwrap();
        }
        if let Some(level) = self.node.level().and_then(|l| l.checked_add(1)) {
            properties.write_usize_property("level", level).unwrap();
        }
        if self.node.is_multiline() {
            properties.write_bool_property("multiline", true).unwrap();
        }
        if let Some(sort_direction) = self.node.sort_direction() {
            properties
                .write_property(
                    "sort",
                    match sort_direction {
                        SortDirection::Ascending => "ascending",
                        SortDirection::Descending => "descending",
                        SortDirection::Other => "other",
                    },
                )
                .unwrap();
        }

        properties.has_properties().then_some(result)
    }

    pub(crate) fn is_enabled(&self) -> bool { !self.node.is_disabled() }
    pub(crate) fn is_focusable(&self) -> bool {
        self.node.is_focusable(&filter)
            && super::document::primary_focusable_document_child(self.node).is_none()
    }
    pub(crate) fn is_focused(&self) -> bool { self.node.is_focused() }

    pub(crate) fn live_setting(&self) -> LiveSetting {
        match self.node.live() {
            Live::Off => Off,
            Live::Polite => Polite,
            Live::Assertive => Assertive,
        }
    }

    pub(crate) fn automation_id(&mut self) -> Option<StrWrapper<'_>> {
        self.node
            .author_id()
            .map(|s| StrWrapper::new(s, self.string_buffer))
    }

    pub(crate) fn class_name(&mut self) -> Option<StrWrapper<'_>> {
        self.node.class_name().map(|s| StrWrapper::new(s, self.string_buffer))
    }

    pub(crate) fn accelerator_key(&mut self) -> Option<StrWrapper<'_>> {
        self.node.keyboard_shortcut().map(|s| StrWrapper::new(s, self.string_buffer))
    }

    pub(crate) fn orientation(&self) -> OrientationType {
        match self.node.orientation() {
            Some(Orientation::Horizontal) => OrientationType_Horizontal,
            Some(Orientation::Vertical) => OrientationType_Vertical,
            None => OrientationType_None,
        }
    }

    pub(crate) fn is_toggle_pattern_supported(&self) -> bool {
        self.node.toggled().is_some() && !self.is_selection_item_pattern_supported()
    }

    pub(crate) fn toggle_state(&self) -> ToggleState {
        match self.node.toggled().unwrap_or(Toggled::False) {
            Toggled::False => ToggleState_Off,
            Toggled::True => ToggleState_On,
            Toggled::Mixed => ToggleState_Indeterminate,
        }
    }

    pub(crate) fn is_invoke_pattern_supported(&self) -> bool {
        if !self.node.is_focusable(&filter) && matches!(self.node.role(), Role::GenericContainer | Role::Group | Role::Main | Role::Region | Role::Form | Role::Complementary | Role::Navigation | Role::Banner | Role::ContentInfo | Role::Search | Role::Menu | Role::ListBox | Role::List) { return false; }
        self.node.is_invocable(&filter)
    }
    pub(crate) fn is_range_value_pattern_supported(&self) -> bool {
        self.node.numeric_value().is_some_and(f64::is_finite)
    }
    pub(crate) fn is_read_only(&self) -> bool { self.node.is_read_only() }
    pub(crate) fn numeric_value(&self) -> f64 {
        self.node.numeric_value().filter(|v| v.is_finite()).unwrap_or(0.0)
    }
    pub(crate) fn min_numeric_value(&self) -> f64 {
        self.node.min_numeric_value().filter(|v| v.is_finite()).unwrap_or(0.0)
    }
    pub(crate) fn max_numeric_value(&self) -> f64 {
        self.node.max_numeric_value().filter(|v| v.is_finite()).unwrap_or(0.0)
    }
    pub(crate) fn numeric_value_step(&self) -> f64 {
        self.node.numeric_value_step().filter(|v| v.is_finite()).unwrap_or(0.0)
    }
    pub(crate) fn is_required(&self) -> bool { self.node.is_required() }
    pub(crate) fn is_scroll_item_pattern_supported(&self) -> bool {
        self.node.supports_action(Action::ScrollIntoView, &filter)
    }

    pub(crate) fn is_value_pattern_supported(&self) -> bool {
        if value_pattern_forbidden(self.node.role()) {
            return false;
        }
        self.node.supports_url() || (self.node.has_value() && !self.node.label_comes_from_value())
    }

    pub(crate) fn value(&mut self) -> WideString<'_> {
        if let Some(url) = self.node.supports_url().then(|| self.node.url()).flatten() {
            let mut result = WideString::new(self.string_buffer);
            result.write_str(url).unwrap();
            return result;
        }
        let mut result = WideString::new(self.string_buffer);
        self.node.write_value(&mut result).unwrap();
        result
    }

    pub(crate) fn is_selection_item_pattern_supported(&self) -> bool {
        match self.node.role() {
            Role::RadioButton | Role::MenuItemRadio => {
                matches!(self.node.toggled(), Some(Toggled::True | Toggled::False))
            }
            Role::ListBoxOption
            | Role::ListItem
            | Role::MenuListOption
            | Role::Tab
            | Role::TreeItem => self.node.is_selected().is_some(),
            Role::GridCell => true,
            _ => false,
        }
    }

    pub(crate) fn is_selected(&self) -> bool {
        match self.node.role() {
            Role::RadioButton | Role::MenuItemRadio => self.node.toggled() == Some(Toggled::True),
            _ => self.node.is_selected().unwrap_or(false),
        }
    }

    pub(crate) fn position_in_set(&self) -> Option<i32> {
        self.node
            .position_in_set()
            .and_then(|p| p.checked_add(1))
            .and_then(|p| i32::try_from(p).ok())
    }

    pub(crate) fn size_of_set(&self) -> Option<i32> {
        // A levelled item in a flat tree carries its own level's set size; read it on item roles
        // before falling back to the container, so containers never report their children's count
        // as their own sibling set size.
        (self.node.is_item_like() || self.node.role() == Role::Row)
            .then(|| self.node.size_of_set())
            .flatten()
            .or_else(|| self.node.size_of_set_from_container(&filter))
            .and_then(|s| s.try_into().ok())
    }

    pub(crate) fn level(&self) -> Option<i32> {
        self.node
            .level()
            .and_then(|level| level.checked_add(1))
            .and_then(|level| level.try_into().ok())
    }

    pub(crate) fn is_selection_pattern_supported(&self) -> bool {
        self.node.is_container_with_selectable_children()
    }

    pub(crate) fn is_multiselectable(&self) -> bool {
        self.node.is_multiselectable()
    }

    pub(crate) fn is_text_pattern_supported(&self) -> bool {
        self.node.supports_text_ranges() || long_text(self.node).is_some()
    }

    pub(crate) fn is_text_child_pattern_supported(&self) -> bool {
        super::document::enclosing_text_container(self.node).is_some()
    }

    /// Whether querying `pattern_id` on this node should trigger lazy `Role::TextRun` expansion
    /// for non-editable static selectable text when no OS screen reader (`SPI_GETSCREENREADER`)
    /// is active. Editable text inputs and non-selectable labels never wake expansion.
    pub(crate) fn should_wake_text_runs(
        &self,
        pattern_id: UIA_PATTERN_ID,
        context: &Context,
    ) -> bool {
        if !matches!(pattern_id, UIA_TextPatternId | UIA_TextPattern2Id | UIA_TextChildPatternId)
            || super::context::in_uia_raise()
            || context.is_text_pattern_requested()
        {
            return false;
        }
        let awaiting = context.is_awaiting_snapshot();
        if pattern_id == UIA_TextChildPatternId {
            if self.node.is_text_input()
                || long_text(self.node).is_some()
                || (self.node.role() == Role::Label
                    && !static_text_node_needs_runs(self.node, awaiting))
            {
                return false;
            }
            let mut cur = self.node.parent();
            while let Some(ancestor) = cur {
                if super::document::is_text_boundary(&ancestor) {
                    return static_text_container_needs_runs(&ancestor, awaiting);
                }
                cur = ancestor.parent();
            }
            return false;
        }
        static_text_node_needs_runs(self.node, awaiting)
    }

    pub(crate) fn is_expand_collapse_pattern_supported(&self) -> bool { self.node.supports_expand_collapse() }

    pub(crate) fn expand_collapse_state(&self) -> ExpandCollapseState {
        match self.node.data().is_expanded() {
            Some(true) => ExpandCollapseState_Expanded,
            Some(false) => ExpandCollapseState_Collapsed,
            None => ExpandCollapseState_LeafNode,
        }
    }

    pub(crate) fn is_password(&self) -> bool { self.node.is_password_input() }

    pub(crate) fn is_dialog(&self) -> bool { self.node.is_dialog() }

    /// UIA heading levels (`HeadingLevel1..9`), matching Chromium's ARIA mapping (default level 2).
    pub(crate) fn heading_level(&self) -> Option<i32> {
        if self.node.role() != Role::Heading {
            return None;
        }
        let level = self.node.level().map_or(2, |l| l.saturating_add(1)).clamp(1, 9) as i32;
        Some(HeadingLevel1 + level - 1)
    }

    /// UIA landmark type IDs for Narrator and NVDA landmark navigation.
    pub(crate) fn landmark_type(&self) -> Option<i32> {
        let id = match self.node.role() {
            Role::Main => UIA_MainLandmarkTypeId,
            Role::Navigation => UIA_NavigationLandmarkTypeId,
            Role::Search => UIA_SearchLandmarkTypeId,
            Role::Form if self.node.label().is_some() => UIA_FormLandmarkTypeId,
            Role::Banner
            | Role::Header
            | Role::Complementary
            | Role::ContentInfo
            | Role::Footer => UIA_CustomLandmarkTypeId,
            Role::Region if self.node.label().is_some() => UIA_CustomLandmarkTypeId,
            _ => return None,
        };
        Some(id)
    }

    pub(crate) fn localized_landmark_type(&mut self) -> Option<StrWrapper<'_>> {
        let name = match self.node.role() {
            Role::Banner | Role::Header => "banner",
            Role::Complementary => "complementary",
            Role::ContentInfo | Role::Footer => "content information",
            Role::Region if self.node.label().is_some() => "region",
            _ => return None,
        };
        Some(StrWrapper::new(name, self.string_buffer))
    }

    pub(crate) fn is_window_pattern_supported(&self) -> bool { self.node.is_dialog() }

    pub(crate) fn is_modal(&self) -> bool { self.node.is_modal() }

    pub(crate) fn is_offscreen(&self) -> bool { matches!(visible_clip_rect(self.node), VisibleClip::Hidden) }

    pub(crate) fn enqueue_property_changes(
        &mut self,
        queue: &mut Vec<QueuedEvent>,
        context: &Arc<Context>,
        element: &ComPtr<IRawElementProviderSimple>,
        old: &mut NodeWrapper<'_>,
    ) {
        self.enqueue_simple_property_changes(queue, context, element, old);
        self.enqueue_pattern_property_changes(queue, element, old);
        self.enqueue_property_implied_events(queue, element, old);
    }

    fn enqueue_property_implied_events(
        &self,
        queue: &mut Vec<QueuedEvent>,
        element: &ComPtr<IRawElementProviderSimple>,
        old: &NodeWrapper<'_>,
    ) {
        if self.is_text_pattern_supported()
            && old.is_text_pattern_supported()
            && self.node.raw_text_selection() != old.node.raw_text_selection()
        {
            queue.push(QueuedEvent::Simple {
                element: element.clone(),
                event_id: UIA_Text_TextSelectionChangedEventId,
            });
        }
    }
}

fn static_text_container_needs_runs(node: &NodeRef<'_>, awaiting_snapshot: bool) -> bool {
    if node.is_text_input()
        || !matches!(node.role(), Role::Document | Role::RootWebArea | Role::Terminal)
        || long_text(node).is_some()
    {
        return false;
    }
    if node.is_text_runs_suppressed() { return true; }
    if !node.tree.has_suppressed_text_runs()
        && (!awaiting_snapshot || !node.tree.has_text_runs())
    {
        return false;
    }
    node.filtered_children(|child| {
        if super::document::is_text_boundary(child) {
            FilterResult::ExcludeSubtree
        } else if child.is_text_runs_suppressed()
            || (awaiting_snapshot && child.role() == Role::TextRun)
        {
            FilterResult::Include
        } else {
            FilterResult::ExcludeNode
        }
    })
    .next()
    .is_some()
}

fn static_text_node_needs_runs(node: &NodeRef<'_>, awaiting_snapshot: bool) -> bool {
    if node.is_text_input() || long_text(node).is_some() {
        return false;
    }
    match node.role() {
        Role::Label => {
            node.is_text_runs_suppressed() || (awaiting_snapshot && node.supports_text_ranges())
        }
        Role::Document | Role::RootWebArea | Role::Terminal => {
            static_text_container_needs_runs(node, awaiting_snapshot)
        }
        _ => false,
    }
}

/// Roles whose text lives solely in `TextPattern` and must never expose `ValuePattern` (or
/// synthesize `document_range().write_text()` inline on focus / `NVDA+Tab`).
#[inline]
pub(crate) fn value_pattern_forbidden(role: Role) -> bool {
    matches!(role, Role::Document | Role::RootWebArea | Role::Terminal)
}

/// Returns the first included `labelled_by` target node ID for `UIA_LabeledByPropertyId`.
pub(crate) fn labeled_by_id(node: &NodeRef<'_>) -> Option<NodeId> {
    node.labelled_by()
        .find(|label| filter(label) == FilterResult::Include)
        .map(|label| label.id())
}

pub(crate) fn long_value_unchanged(new: &NodeRef<'_>, old: &NodeRef<'_>) -> bool {
    long_text(new).is_some() && long_text(old).is_some() && new.raw_value() == old.raw_value()
}

pub(crate) fn enqueue_property_change(
    queue: &mut Vec<QueuedEvent>,
    element: &ComPtr<IRawElementProviderSimple>,
    property_id: UIA_PROPERTY_ID,
    old_value: Variant,
    new_value: Variant,
) {
    let old_value: ComVariant = old_value.into();
    let new_value: ComVariant = new_value.into();
    queue.push(QueuedEvent::PropertyChanged {
        element: element.clone(),
        property_id,
        old_value,
        new_value,
    });
}

macro_rules! properties {
    ($(($id:ident, $m:ident)),+) => {
        impl NodeWrapper<'_> {
            pub(crate) fn get_property_value(&mut self, property_id: UIA_PROPERTY_ID) -> Variant {
                match property_id {
                    $($id => self.$m().into(),)*
                    _ => Variant::empty(),
                }
            }

            fn enqueue_simple_property_changes(
                &mut self,
                queue: &mut Vec<QueuedEvent>,
                context: &Arc<Context>,
                element: &ComPtr<IRawElementProviderSimple>,
                old: &mut NodeWrapper<'_>,
            ) {
                let is_text_input = self.node.is_text_input();
                $({
                    let old_value = old.$m();
                    let new_value = self.$m();
                    if old_value != new_value
                        && !($id == UIA_HelpTextPropertyId && is_text_input)
                    {
                        enqueue_property_change(
                            queue,
                            element,
                            $id,
                            old_value.into(),
                            new_value.into(),
                        );
                    }
                })*

                let mut old_controls = old
                    .node
                    .controls()
                    .filter(|c| filter(c) == FilterResult::Include)
                    .map(|c| c.id());
                let mut new_controls = self
                    .node
                    .controls()
                    .filter(|c| filter(c) == FilterResult::Include)
                    .map(|c| c.id());
                let mut changed = false;
                let mut new_ids = Vec::new();
                loop {
                    match (old_controls.next(), new_controls.next()) {
                        (Some(a), Some(b)) => {
                            if a != b {
                                changed = true;
                            }
                            new_ids.push(b);
                        }
                        (None, Some(b)) => {
                            changed = true;
                            new_ids.push(b);
                        }
                        (Some(_), None) => {
                            changed = true;
                        }
                        (None, None) => break,
                    }
                }
                if changed {
                    let controls: Vec<ComPtr<IUnknown>> = new_ids
                        .into_iter()
                        .filter_map(|id| context.get_or_create_platform_node(id).ok())
                        .map(|n| n.into_unknown())
                        .collect();
                    enqueue_property_change(
                        queue,
                        element,
                        UIA_ControllerForPropertyId,
                        Variant::empty(),
                        controls.into(),
                    );
                }

                let old_labeled_by = labeled_by_id(old.node);
                let new_labeled_by = labeled_by_id(self.node);
                if old_labeled_by != new_labeled_by {
                    let new_value = new_labeled_by
                        .and_then(|id| context.get_or_create_platform_node(id).ok())
                        .map(PlatformNodeHandle::into_unknown)
                        .into();
                    enqueue_property_change(
                        queue,
                        element,
                        UIA_LabeledByPropertyId,
                        Variant::empty(),
                        new_value,
                    );
                }
            }
        }
    };
}

properties! {
    (UIA_ControlTypePropertyId, control_type),
    (UIA_LocalizedControlTypePropertyId, localized_control_type),
    (UIA_AriaRolePropertyId, aria_role),
    (UIA_NamePropertyId, exposed_name),
    (UIA_FullDescriptionPropertyId, description),
    (UIA_CulturePropertyId, culture),
    (UIA_HelpTextPropertyId, placeholder),
    (UIA_IsContentElementPropertyId, is_content_element),
    (UIA_IsControlElementPropertyId, is_content_element),
    (UIA_IsEnabledPropertyId, is_enabled),
    (UIA_IsKeyboardFocusablePropertyId, is_focusable),
    (UIA_IsOffscreenPropertyId, is_offscreen),
    (UIA_HasKeyboardFocusPropertyId, is_focused),
    (UIA_LiveSettingPropertyId, live_setting),
    (UIA_AutomationIdPropertyId, automation_id),
    (UIA_ClassNamePropertyId, class_name),
    (UIA_AcceleratorKeyPropertyId, accelerator_key),
    (UIA_OrientationPropertyId, orientation),
    (UIA_IsRequiredForFormPropertyId, is_required),
    (UIA_IsPasswordPropertyId, is_password),
    (UIA_LevelPropertyId, level),
    (UIA_PositionInSetPropertyId, position_in_set),
    (UIA_SizeOfSetPropertyId, size_of_set),
    (UIA_AriaPropertiesPropertyId, aria_properties),
    (UIA_IsDialogPropertyId, is_dialog),
    (UIA_HeadingLevelPropertyId, heading_level),
    (UIA_LandmarkTypePropertyId, landmark_type),
    (UIA_LocalizedLandmarkTypePropertyId, localized_landmark_type)
}